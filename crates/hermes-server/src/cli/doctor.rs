//! `hermes-server doctor`: looks at everything that commonly goes wrong and says what to do.
//! It only reads: run as another account than the server's, nothing may end up with a wrong owner.

use std::path::Path;
use std::process::ExitCode;

use hermes_proto::api::{HealthCheck, HealthLevel};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::{healthcheck, load_or_report, small_runtime};
use crate::config::{Config, RegistrationMode};
use crate::live_config::{self, Values};

/// The database, to read only. `None` if there is none yet or it can't be opened.
async fn open_db(config: &Config) -> Option<SqlitePool> {
    let path = config.storage.data_dir.join(crate::db::DB_FILE);
    if !path.is_file() {
        return None;
    }
    // Without a write-ahead log nobody has it open; SQLite would otherwise make files beside it.
    let unused = !path.with_extension("db-wal").exists();
    let options = SqliteConnectOptions::new()
        .filename(&path)
        .read_only(true)
        .immutable(unused);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .ok()
}

/// What was changed in the app and wins over the config file.
pub(super) struct InApp {
    pub values: Values,
    pub registration: Option<RegistrationMode>,
}

async fn in_app(db: &SqlitePool) -> InApp {
    InApp {
        values: (crate::db::state::config_overrides(db).await).unwrap_or_default(),
        registration: (crate::db::state::registration_override(db).await)
            .ok()
            .flatten(),
    }
}

/// `config` as the running server has it, and what was changed in the app.
pub(super) fn as_running(config: &Config) -> Option<(Config, InApp)> {
    small_runtime()?.block_on(async {
        let db = open_db(config).await?;
        let changed = in_app(&db).await;
        db.close().await;
        Some((applied(config, &changed), changed))
    })
}

fn applied(config: &Config, changed: &InApp) -> Config {
    let mut now = live_config::at_start(config, changed.values.clone());
    if let Some(mode) = changed.registration {
        now.registration.mode = mode;
    }
    now
}

pub(super) fn run(path: &Path) -> ExitCode {
    let Some(loaded) = load_or_report(path) else {
        return ExitCode::FAILURE;
    };
    let Some(runtime) = small_runtime() else {
        return ExitCode::FAILURE;
    };
    let mut found = vec![settings(path, loaded.file_found)];
    let config = loaded.config;
    runtime.block_on(async {
        let db = open_db(&config).await;
        let config = match &db {
            Some(db) => applied(&config, &in_app(db).await),
            None => config,
        };
        let running = healthcheck::check(&config).await;
        found.push(server(&config, &running));
        found.extend(crate::checks::run(&config, db.as_ref(), running.is_ok()).await);
        if let Some(db) = db {
            db.close().await;
        }
    });
    let count = |level| found.iter().filter(|c| c.level == level).count();
    for check in &found {
        println!("{}", line(check));
    }
    let (problems, advice) = (count(HealthLevel::Problem), count(HealthLevel::Advice));
    match (problems, advice) {
        (0, 0) => println!("\nAll good."),
        (0, n) => println!("\nNo problems, {n} to look at."),
        (p, n) => println!("\nProblems: {p}. To look at: {n}."),
    }
    if problems == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn line(check: &HealthCheck) -> String {
    let mark = match check.level {
        HealthLevel::Good => " ok ",
        HealthLevel::Problem => "FIX ",
        HealthLevel::Advice | HealthLevel::Unknown => "look",
    };
    let mut out = format!("[{mark}] {}: {}", check.about, check.text);
    if !check.fix.is_empty() {
        out.push_str(&format!("\n       -> {}", check.fix));
    }
    out
}

fn settings(path: &Path, found: bool) -> HealthCheck {
    let check = |level, text: String, fix: &str| HealthCheck {
        level,
        about: "Settings".into(),
        text,
        fix: fix.into(),
    };
    if !found {
        return check(
            HealthLevel::Good,
            format!(
                "There is no {}; environment variables and defaults count.",
                path.display()
            ),
            "",
        );
    }
    let new = std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|text| crate::config_file::missing(&text))
        .unwrap_or_default();
    match new.len() {
        0 => check(
            HealthLevel::Good,
            format!("{} is valid.", path.display()),
            "",
        ),
        n => check(
            HealthLevel::Good,
            format!(
                "{} is valid. {n} settings are not in it and have their defaults.",
                path.display()
            ),
            "`hermes-server config update` adds them, with what they are for.",
        ),
    }
}

fn server(config: &Config, running: &Result<(), String>) -> HealthCheck {
    let port = config.network.port;
    let (level, text, fix) = match running {
        Ok(()) => (
            HealthLevel::Good,
            format!("Hermes runs and answers on port {port}."),
            "",
        ),
        // Whether something else is there: try to take the port ourselves.
        Err(why) => match crate::bind::listen(config) {
            Ok(_) => (
                HealthLevel::Advice,
                "Hermes is not running, so whether people can reach it was not checked.".into(),
                "Start it, then run this again.",
            ),
            Err(err) => (
                HealthLevel::Problem,
                format!("Hermes does not answer ({why}), and {err}."),
                "",
            ),
        },
    };
    HealthCheck {
        level,
        about: "Server".into(),
        text,
        fix: fix.into(),
    }
}
