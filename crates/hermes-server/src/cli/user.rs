//! `hermes-server user …` (PLAN.md section 9.1): account administration straight on the
//! database. Safe while the server runs; it applies the changes within 10 seconds.

use std::path::Path;
use std::process::ExitCode;

use clap::Subcommand;
use hermes_proto::id::Id;

use super::{load_or_report, small_runtime};
use crate::db::{self, Db};

#[derive(Debug, Subcommand)]
pub enum UserCommand {
    /// List every account.
    List,
    /// Set a new random password, sign the user out everywhere and print the password.
    ResetPassword { username: String },
    /// Give (`true`) or take (`false`) instance admin rights.
    SetAdmin {
        username: String,
        #[arg(action = clap::ArgAction::Set)]
        admin: bool,
    },
    /// Disable an account and sign it out everywhere.
    Disable { username: String },
    /// Enable a disabled account again.
    Enable { username: String },
    /// Turn off two-factor login, for someone who lost their authenticator.
    Disable2fa { username: String },
    /// Let an account go without a `#1234` tag (`true`), or give it one again (`false`).
    SetTagless {
        username: String,
        #[arg(action = clap::ArgAction::Set)]
        tagless: bool,
    },
    /// Make an account an instance owner. Asks you to type the username to confirm.
    SetOwner {
        username: String,
        /// Skip the typed confirmation, for scripts.
        #[arg(long)]
        yes_i_understand: bool,
    },
    /// Make an instance owner an ordinary account again (admin rights stay).
    UnsetOwner { username: String },
}

/// What `set-owner` prints before it asks. Plain text: it is read over SSH in any terminal.
const OWNER_WARNING: &str = "\
WARNING: an instance owner can do anything in the app:
  - delete any account
  - change every instance setting
  - read the admin log
  - take over any server
Nobody can disable, demote or delete an owner from the app, not even another owner.
Only someone with access to this server's command line can undo this.";

/// Whether `answer` (a typed line) confirms the account `handle`.
fn confirms(answer: &str, handle: &str) -> bool {
    answer.trim().trim_start_matches('@').to_lowercase() == handle
}

/// A random password of 16 letters and digits (no look-alikes such as 0/O and 1/l).
pub fn random_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut bytes = [0u8; 16];
    rand::fill(&mut bytes);
    bytes
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect()
}

pub fn run(path: &Path, command: UserCommand) -> ExitCode {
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

async fn find(db: &Db, username: &str) -> Result<(Id, String, bool, bool), String> {
    let login = username.trim_start_matches('@').to_lowercase();
    let handle = db::auth::resolve_handle(&db.read, &login)
        .await
        .map_err(|e| format!("Database error: {e}"))?
        .map_err(|()| format!("Several accounts are called {username:?}: add the # number"))?
        .ok_or_else(|| format!("There is no user called {username:?}"))?;
    db::users::by_username(&db.read, &handle)
        .await
        .map_err(|e| format!("Database error: {e}"))?
        .ok_or_else(|| format!("There is no user called {username:?}"))
}

async fn execute(db: &Db, command: UserCommand) -> Result<(), String> {
    let dberr = |e: sqlx::Error| format!("Database error: {e}");
    match command {
        UserCommand::List => {
            let users = db::users::list(&db.read).await.map_err(dberr)?;
            println!("{:<20} {:<24} {:<10} created", "ID", "username", "flags");
            for u in users {
                let mut flags = Vec::new();
                if u.instance_owner {
                    flags.push("owner");
                }
                if u.instance_admin {
                    flags.push("admin");
                }
                if u.disabled {
                    flags.push("disabled");
                }
                if u.pending_deletion {
                    flags.push("deleting");
                }
                let name = match u.display_name {
                    Some(d) => format!("{} ({d})", u.username),
                    None => u.username,
                };
                println!(
                    "{:<20} {:<24} {:<10} {}",
                    u.id.to_string(),
                    name,
                    flags.join(","),
                    crate::time::format_date(u.created_at)
                );
            }
        }
        UserCommand::SetOwner {
            username,
            yes_i_understand,
        } => {
            let (id, handle, ..) = find(db, &username).await?;
            if !yes_i_understand {
                println!("{OWNER_WARNING}");
                print!("\nType the username ({handle}) to make it an owner: ");
                std::io::Write::flush(&mut std::io::stdout()).map_err(|e| e.to_string())?;
                let mut answer = String::new();
                std::io::stdin()
                    .read_line(&mut answer)
                    .map_err(|e| format!("Could not read the answer: {e}"))?;
                if !confirms(&answer, &handle) {
                    return Err("Cancelled: nothing changed.".to_owned());
                }
            }
            let mut conn = db.write.acquire().await.map_err(dberr)?;
            db::users::set_owner(&mut conn, id, true)
                .await
                .map_err(dberr)?;
            println!("{handle} is now an instance owner.");
        }
        UserCommand::UnsetOwner { username } => {
            let (id, handle, ..) = find(db, &username).await?;
            let mut conn = db.write.acquire().await.map_err(dberr)?;
            db::users::set_owner(&mut conn, id, false)
                .await
                .map_err(dberr)?;
            println!("{handle} is no longer an instance owner.");
        }
        UserCommand::Disable2fa { username } => {
            let (id, handle, ..) = find(db, &username).await?;
            db::auth::clear_totp(&db.write, id).await.map_err(dberr)?;
            println!("Two-factor login is off for {handle}.");
        }
        UserCommand::SetTagless { username, tagless } => {
            let (id, handle, ..) = find(db, &username).await?;
            let (name, tag) = hermes_proto::models::split_handle(&handle);
            let new = if tagless == tag.is_none() {
                handle.clone()
            } else if tagless {
                name.to_owned()
            } else {
                let start = rand::random_range(0..9999u16);
                let mut free = None;
                for i in 0..9999u16 {
                    let candidate = format!("{name}#{:04}", (start + i) % 9999 + 1);
                    if db::users::by_username(&db.read, &candidate)
                        .await
                        .map_err(dberr)?
                        .is_none()
                    {
                        free = Some(candidate);
                        break;
                    }
                }
                free.ok_or_else(|| format!("All tags of {name:?} are taken"))?
            };
            if new != handle {
                if tagless
                    && db::users::by_username(&db.read, &new)
                        .await
                        .map_err(dberr)?
                        .is_some()
                {
                    return Err(format!("Another account is already called {new:?}"));
                }
                let mut conn = db.write.acquire().await.map_err(dberr)?;
                db::users::set_handle(&mut conn, id, &new)
                    .await
                    .map_err(dberr)?;
            }
            println!("{handle} is now {new}.");
        }
        UserCommand::ResetPassword { username } => {
            let (id, name, ..) = find(db, &username).await?;
            let password = random_password();
            // An account whose password stays on its devices keeps it that way.
            let moved = matches!(
                db::auth::password_kdf(&db.read, &name)
                    .await
                    .map_err(dberr)?,
                Some(Some(_))
            );
            let (sent, kdf) = if moved {
                let kdf = crate::auth::derived::new_kdf();
                let secret = crate::auth::derived::sign_in_secret(&password, &kdf)
                    .map_err(|e| format!("Could not make the sign-in secret: {e}"))?;
                (secret, Some(kdf))
            } else {
                (password.clone(), None)
            };
            let hash = crate::auth::hash_password(sent)
                .await
                .map_err(|e| format!("Could not hash the password: {}", e.0.message))?;
            let mut tx = db.write.begin().await.map_err(dberr)?;
            db::auth::set_password_hash(&mut tx, id, &hash, kdf.as_ref())
                .await
                .map_err(dberr)?;
            db::key_backups::drop_password_lock(&mut tx, id)
                .await
                .map_err(dberr)?;
            let revoked = db::auth::delete_other_sessions(&mut tx, id, Id(0))
                .await
                .map_err(dberr)?;
            tx.commit().await.map_err(dberr)?;
            println!("New password for {name}: {password}");
            println!(
                "{} session(s) signed out. Ask them to change it in Settings → Account.",
                revoked.len()
            );
        }
        UserCommand::SetAdmin { username, admin } => {
            let (id, name, disabled, _) = find(db, &username).await?;
            let mut tx = db.write.begin().await.map_err(dberr)?;
            db::users::set_flags(&mut tx, id, disabled, admin)
                .await
                .map_err(dberr)?;
            tx.commit().await.map_err(dberr)?;
            println!(
                "{name} is {} an instance admin",
                if admin { "now" } else { "no longer" }
            );
        }
        UserCommand::Disable { username } => {
            let (id, name, _, admin) = find(db, &username).await?;
            let mut tx = db.write.begin().await.map_err(dberr)?;
            db::users::set_flags(&mut tx, id, true, admin)
                .await
                .map_err(dberr)?;
            let revoked = db::auth::delete_other_sessions(&mut tx, id, Id(0))
                .await
                .map_err(dberr)?;
            tx.commit().await.map_err(dberr)?;
            println!(
                "{name} is disabled; {} session(s) signed out",
                revoked.len()
            );
        }
        UserCommand::Enable { username } => {
            let (id, name, _, admin) = find(db, &username).await?;
            let mut tx = db.write.begin().await.map_err(dberr)?;
            db::users::set_flags(&mut tx, id, false, admin)
                .await
                .map_err(dberr)?;
            tx.commit().await.map_err(dberr)?;
            println!("{name} can sign in again");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_confirmation_needs_the_exact_name() {
        assert!(confirms("alice\n", "alice"));
        assert!(confirms("  @Alice \r\n", "alice"));
        assert!(!confirms("yes\n", "alice"));
        assert!(!confirms("\n", "alice"));
        assert!(!confirms("alice#0001", "alice"));
    }

    #[test]
    fn passwords_are_long_and_unambiguous() {
        let p = random_password();
        assert_eq!(p.len(), 16);
        assert!(p.chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(!p.contains(['0', 'O', '1', 'l', 'I']));
        assert_ne!(random_password(), p);
    }
}
