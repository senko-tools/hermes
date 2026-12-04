//! Crash logs (PLAN.md section 20, Phase 8): a panic writes `crash-YYYY-MM-DD-HHMMSS.log` (local
//! time) with the message, where it happened, a backtrace and the last lines of the log into the
//! logs folder, so users can attach it to a bug report. The previous panic hook still runs (it
//! restores the terminal in the TUI). They are deleted after 3 days (see [`crate::logs`]). The
//! GUI offers the newest one on its next start (#37).
//!
//! Only panics write one. A process that is ended from outside or aborts (a stack overflow, an
//! out-of-memory abort, a crash in a driver or in native code such as the GPU's) leaves none;
//! the log then simply stops. A hang is caught by the watchdog (`freeze-*.log`) instead.

use std::io::Write;
use std::path::{Path, PathBuf};

/// How much of the log goes into a crash report.
const LOG_LINES: usize = 200;

/// Installs the hook; `app` names the program in the log (`hermes`, `hermes-tui`).
pub fn install(logs_dir: PathBuf, app: &'static str) {
    let previous = std::panic::take_hook();
    let offset_secs = crate::time::local_offset_secs();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_owned());
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let mut text = report(app, &message, &location, &backtrace.to_string());
        let log = logs_dir.join(crate::logs::latest_name(app));
        if let Some(lines) = last_lines(&log, LOG_LINES) {
            text.push_str(&format!("\nlast {LOG_LINES} log lines:\n{lines}"));
        }
        let written = write(&logs_dir, &text, offset_secs);
        // First the previous hook: in the TUI it gives the terminal back.
        previous(info);
        match written {
            Ok(path) => eprintln!("{app} crashed; details were saved to {}", path.display()),
            Err(err) => eprintln!("{app} crashed and the crash log could not be written: {err}"),
        }
    }));
}

/// The text of a crash log.
pub fn report(app: &str, message: &str, location: &str, backtrace: &str) -> String {
    format!(
        "{app} {} crashed\nsystem: {} {}\ntime (unix ms): {}\npanic: {message}\nat: {location}\n\n\
         backtrace:\n{backtrace}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::core::now_ms(),
    )
}

/// The last `n` lines of a text file. Reads only its end, so a long day's log stays cheap.
fn last_lines(path: &Path, n: usize) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 256 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let mut tail = lines[lines.len().saturating_sub(n)..].join("\n");
    tail.push('\n');
    Some(tail)
}

/// The newest crash report in `dir` (their names are dated, so the greatest name).
pub fn newest_report(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("crash-") && n.ends_with(".log"))
        })
        .max()
}

/// The newest crash report if it was not offered yet (`offered`: the file name of the last one
/// that was).
pub fn unoffered_report(dir: &Path, offered: &str) -> Option<PathBuf> {
    newest_report(dir).filter(|path| path.file_name().and_then(|n| n.to_str()) != Some(offered))
}

fn write(dir: &Path, text: &str, offset_secs: i64) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    // Threads that panic in the same second find the same free name: only one may take it.
    let mut tries = 0;
    loop {
        let path =
            crate::logs::report_path(dir, "crash", "log", crate::core::now_ms(), offset_secs);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(text.as_bytes())?;
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && tries < 10 => {
                tries += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_name_the_panic() {
        let text = report("hermes", "boom", "src/x.rs:3", "frames");
        assert!(text.starts_with("hermes "));
        assert!(text.contains("panic: boom\nat: src/x.rs:3"));
        assert!(text.contains("backtrace:\nframes"));
        let dir = std::env::temp_dir().join(format!("hermes-crash-test-{}", std::process::id()));
        let path = write(&dir, &text, 0).unwrap();
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("crash-20")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_newest_report_is_offered_once_with_the_end_of_the_log() {
        let dir = std::env::temp_dir().join(format!("hermes-crash-offer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(newest_report(&dir), None);
        for name in [
            "crash-2026-12-01-101010.log",
            "crash-2026-12-03-090000.log",
            "freeze-2026-12-04-000000.log",
        ] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let newest = newest_report(&dir).unwrap();
        assert!(newest.ends_with("crash-2026-12-03-090000.log"));
        assert_eq!(unoffered_report(&dir, "").as_ref(), Some(&newest));
        assert_eq!(unoffered_report(&dir, "crash-2026-12-03-090000.log"), None);

        let log: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.join("latest.log"), log).unwrap();
        let tail = last_lines(&dir.join("latest.log"), 200).unwrap();
        assert!(tail.starts_with("line 301\n") && tail.ends_with("line 500\n"));
        assert_eq!(last_lines(&dir.join("none.log"), 200), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
