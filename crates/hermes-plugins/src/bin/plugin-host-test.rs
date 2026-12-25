//! Stands in for Hermes in the tests: runs a plugin, or tries what a locked-in process can do.

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some(hermes_plugins::HOST_FLAG) => hermes_plugins::host::main(),
        Some("--probe") => {
            if let Err(err) = hermes_plugins::lock_down() {
                println!("not locked: {err}");
                return ExitCode::FAILURE;
            }
            // The test put the file beside this program.
            let file = format!("{}.secret", std::env::args().next().unwrap_or_default());
            let system = if cfg!(windows) {
                "cmd.exe"
            } else {
                "/bin/true"
            };
            println!("read {}", std::fs::read(&file).is_ok());
            println!("write {}", std::fs::write(&file, "changed").is_ok());
            println!(
                "spawn {}",
                std::process::Command::new(system).spawn().is_ok()
            );
            println!(
                "listen {}",
                std::net::TcpListener::bind("127.0.0.1:0").is_ok()
            );
            println!("thread {}", std::thread::spawn(|| 1).join().is_ok());
            println!("environment {}", std::env::vars_os().count());
            ExitCode::SUCCESS
        }
        _ => ExitCode::FAILURE,
    }
}
