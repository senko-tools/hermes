//! `hermes-server channels …`: channel housekeeping straight on the database. Safe while the
//! server runs.

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::ExitCode;

use clap::Subcommand;

use super::{load_or_report, small_runtime};
use crate::db::{self, Db};

#[derive(Debug, Subcommand)]
pub enum ChannelsCommand {
    /// Delete the messages left in voice channels from before they lost their text chat.
    /// Clients no longer show them; this removes them from the database too.
    PurgeVoiceText {
        /// Do not ask before deleting.
        #[arg(long)]
        yes: bool,
    },
}

pub fn run(path: &Path, command: ChannelsCommand) -> ExitCode {
    let Some(loaded) = load_or_report(path) else {
        return ExitCode::FAILURE;
    };
    let Some(runtime) = small_runtime() else {
        return ExitCode::FAILURE;
    };
    let data_dir = loaded.config.storage.data_dir.clone();
    runtime.block_on(async move {
        let db = match Db::open(&data_dir).await {
            Ok(db) => db,
            Err(err) => {
                eprintln!(
                    "Could not open the database in {}: {err}",
                    data_dir.display()
                );
                return ExitCode::FAILURE;
            }
        };
        let code = match execute(&db, command).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        };
        db.close().await;
        code
    })
}

async fn execute(db: &Db, command: ChannelsCommand) -> Result<(), String> {
    let dberr = |e: sqlx::Error| format!("Database error: {e}");
    match command {
        ChannelsCommand::PurgeVoiceText { yes } => {
            let count = db::messages::count_voice_channel_text(&db.read)
                .await
                .map_err(dberr)?;
            if count == 0 {
                println!("No voice channel holds any messages.");
                return Ok(());
            }
            if !yes && !confirm(&format!("Delete {count} messages left in voice channels?")) {
                println!("Nothing was deleted.");
                return Ok(());
            }
            let deleted = purge_voice_text(db).await.map_err(dberr)?;
            println!("Deleted {deleted} messages from voice channels.");
        }
    }
    Ok(())
}

/// Deletes every message left in a voice channel; returns how many.
pub async fn purge_voice_text(db: &Db) -> Result<usize, sqlx::Error> {
    let mut tx = db.write.begin().await?;
    let deleted = db::messages::delete_voice_channel_text(&mut tx).await?;
    tx.commit().await?;
    Ok(deleted)
}

/// Asks on the terminal; only `y` or `yes` goes ahead.
fn confirm(question: &str) -> bool {
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}
