use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use hermes_bot::{folder, folder::Folder, run};

/// Runs bots for Hermes. The guide is docs/bots.md.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Makes a folder with a bot that works, to change from there
    New { folder: PathBuf },
    /// Runs the bot in a folder
    Run {
        #[arg(default_value = ".")]
        folder: PathBuf,
    },
}

fn main() -> ExitCode {
    // The script's own process: nothing else may happen in it.
    if std::env::args().nth(1).as_deref() == Some(hermes_plugins::HOST_FLAG) {
        return hermes_plugins::host::main();
    }
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "warn,hermes_bot=info".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();
    let result = match Args::parse().command {
        Command::New { folder } => new(&folder),
        Command::Run { folder } => start(&folder),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("hermes-bot: {why}");
            ExitCode::FAILURE
        }
    }
}

fn new(dir: &std::path::Path) -> Result<(), String> {
    let made = folder::new(dir)?;
    println!("Made a bot in {}.", dir.display());
    println!("In Hermes, open Settings, Bots, make a bot there and copy its key.");
    if std::io::stdin().is_terminal() {
        print!("Paste the key here (or press Enter to do it later): ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        if !line.trim().is_empty() {
            made.write_key(&line)?;
            println!("Start it with: hermes-bot run {}", dir.display());
            return Ok(());
        }
    }
    println!(
        "Put the key in {}, then: hermes-bot run {}",
        dir.join(folder::KEY).display(),
        dir.display()
    );
    Ok(())
}

#[tokio::main]
async fn start(dir: &std::path::Path) -> Result<(), String> {
    let folder = Folder::read(dir)?;
    folder.has_main()?;
    let key = folder.key()?;
    let options = run::Options {
        exe: std::env::current_exe().map_err(|e| e.to_string())?,
    };
    tokio::select! {
        result = run::run(folder, key, options) => result,
        _ = stopped() => Ok(()),
    }
}

/// Ctrl+C, or what systemd sends.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
