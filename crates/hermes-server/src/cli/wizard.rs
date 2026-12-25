//! `hermes-server setup`: asks what a server needs to know and writes the config.

use std::io::{self, BufRead, IsTerminal, Write};
use std::net::IpAddr;
use std::path::Path;
use std::process::ExitCode;

use toml_edit::Value;

use crate::checks::{home_address, is_private};
use crate::config::{self, DEFAULT_TEMPLATE};
use crate::config_file;

/// Who should reach the server.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Home,
    Internet,
    Proxy,
}

/// Whether to offer the questions on `run`: started by hand, and nothing says how to run.
/// Hosting panels and containers have a terminal too, but set variables.
pub(super) fn offered(path: &Path) -> bool {
    let configured = std::env::vars_os().any(|(key, _)| {
        let key = key.to_string_lossy();
        key.starts_with("HERMES__") || key == "SERVER_PORT"
    });
    !path.exists() && !configured && io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Asks whether to set up now. `None`: go on without.
pub(super) fn offer(path: &Path) -> Option<ExitCode> {
    println!("There is no {} yet.", path.display());
    let yes = ask(
        &mut io::stdin().lock(),
        &mut io::stdout(),
        "Answer a few questions to set Hermes up? (y/n)",
        "y",
        |a| match a.to_ascii_lowercase().as_str() {
            "y" | "yes" => Ok(true),
            "n" | "no" => Ok(false),
            _ => Err("Type y or n.".into()),
        },
    );
    match yes {
        Ok(true) => match write(path, &mut io::stdin().lock(), &mut io::stdout()) {
            Ok(()) => None,
            Err(err) => {
                eprintln!("{err}");
                Some(ExitCode::FAILURE)
            }
        },
        Ok(false) | Err(_) => None,
    }
}

pub(super) fn run(path: &Path) -> ExitCode {
    match write(path, &mut io::stdin().lock(), &mut io::stdout()) {
        Ok(()) => {
            println!(
                "\nStart the server with `hermes-server run`. It shows a link that makes your \
                 account.\n`hermes-server doctor` checks whether everything works."
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

/// Asks until `check` takes the answer; an empty one is the `default`.
fn ask<T>(
    input: &mut impl BufRead,
    out: &mut impl Write,
    question: &str,
    default: &str,
    check: impl Fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    loop {
        let shown = match default {
            "" => format!("{question}: "),
            default => format!("{question} [{default}]: "),
        };
        write!(out, "{shown}")
            .and_then(|()| out.flush())
            .map_err(|e| e.to_string())?;
        let mut line = String::new();
        if input.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("\nStopped; nothing was changed.".into());
        }
        let answer = match line.trim() {
            "" => default,
            answer => answer,
        };
        match check(answer) {
            Ok(value) => return Ok(value),
            Err(why) => writeln!(out, "  {why}").map_err(|e| e.to_string())?,
        }
    }
}

/// A host name or IP address, however it was pasted.
fn address(text: &str) -> Result<String, String> {
    let text = text.trim();
    let text = (text.strip_prefix("https://"))
        .or_else(|| text.strip_prefix("http://"))
        .unwrap_or(text)
        .trim_end_matches('/');
    if let Ok(ip) = text.trim_matches(['[', ']']).parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    if text.contains(':') {
        return Err("Without the port; that is asked next.".into());
    }
    let fine = text.len() <= 253
        && text.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    if fine {
        Ok(text.to_ascii_lowercase())
    } else {
        Err("A name like chat.example.com, or an IP address.".into())
    }
}

fn port(text: &str) -> Result<u16, String> {
    match text.parse() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err("A number from 1 to 65535.".into()),
    }
}

/// Asks, writes the config to `path` and says what else has to be done.
fn write(path: &Path, input: &mut impl BufRead, out: &mut impl Write) -> Result<(), String> {
    let before = match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => Some(text),
        Ok(_) => None,
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    let mut say = |text: &str| writeln!(out, "{text}").map_err(|e| e.to_string());
    if before.is_some() {
        say(&format!(
            "{} exists: only what is asked here changes, and a copy is kept.",
            path.display()
        ))?;
    }
    say("Who should reach this server?\n\
         \x20 1  People in my home network\n\
         \x20 2  Anyone on the internet, directly\n\
         \x20 3  Anyone on the internet, through nginx, Caddy or another web server here")?;
    let reach = ask(input, out, "1, 2 or 3", "2", |a| match a {
        "1" => Ok(Reach::Home),
        "2" => Ok(Reach::Internet),
        "3" => Ok(Reach::Proxy),
        _ => Err("Type 1, 2 or 3.".into()),
    })?;
    let here = home_address().map(|ip| ip.to_string()).unwrap_or_default();
    let host = match reach {
        Reach::Home => ask(input, out, "This machine's address at home", &here, address)?,
        _ => ask(input, out, "Its domain or public IP address", "", |a| {
            let host = address(a)?;
            match host.parse::<IpAddr>() {
                Ok(ip) if is_private(ip) => {
                    Err("That one works only at home; look for \"what is my IP\".".into())
                }
                _ => Ok(host),
            }
        })?,
    };
    let name = ask(input, out, "A name for the server", "Hermes", |a| {
        match a.chars().count() {
            1..=64 => Ok(a.to_owned()),
            _ => Err("At most 64 letters.".into()),
        }
    })?;
    let port = ask(input, out, "Port", "7700", port)?;

    let mut changes: Vec<(&str, Value)> = vec![
        ("instance.name", name.into()),
        ("instance.public_host", host.clone().into()),
        ("network.port", i64::from(port).into()),
    ];
    if reach == Reach::Proxy {
        let local: toml_edit::Array = ["127.0.0.1", "::1"].into_iter().collect();
        changes.push(("instance.public_port", 443.into()));
        changes.push(("network.trusted_proxies", local.into()));
        changes.push(("tls.mode", "off".into()));
    } else {
        changes.push(("instance.public_port", 0.into()));
        if before.is_none() {
            changes.push(("tls.mode", "self_signed".into()));
        }
    }
    let text = config_file::with(before.as_deref().unwrap_or(DEFAULT_TEMPLATE), &changes)?;
    let failed = |err| format!("{} could not be written: {err}", path.display());
    let kept = config_file::replace(path, &text).map_err(failed)?;
    config::load(path).map_err(|err| format!("{} still has mistakes:\n{err}", path.display()))?;

    let mut say = |text: &str| writeln!(out, "{text}").map_err(|e| e.to_string());
    say(&format!("\nWrote {}.", path.display()))?;
    if let Some(kept) = kept {
        say(&format!("The one before is {}.", kept.display()))?;
    }
    say(&next_steps(reach, &host, port, &here))
}

/// What is left to do outside of Hermes.
fn next_steps(reach: Reach, host: &str, port: u16, here: &str) -> String {
    let mut out = String::from("\nLet it through this machine's firewall:\n");
    let both = reach != Reach::Proxy;
    if cfg!(windows) {
        out.push_str("  (in PowerShell as administrator)\n");
        for protocol in ["TCP", "UDP"].iter().skip(usize::from(!both)) {
            out.push_str(&format!(
                "  New-NetFirewallRule -DisplayName \"Hermes {protocol}\" -Direction Inbound \
                 -Action Allow -Protocol {protocol} -LocalPort {port}\n"
            ));
        }
    } else {
        for protocol in ["tcp", "udp"].iter().skip(usize::from(!both)) {
            out.push_str(&format!("  sudo ufw allow {port}/{protocol}\n"));
        }
        out.push_str("  (or the same ports with firewalld, or in your host's control panel)\n");
    }
    if reach == Reach::Proxy {
        out.push_str(&format!(
            "UDP {port} is for voice, which goes around the web server.\n\
             Pass {host} on to http://127.0.0.1:{port} in the web server, WebSockets too. \
             Examples: https://github.com/senko-tools/hermes/blob/main/docs/self-hosting.md"
        ));
    } else if reach == Reach::Internet {
        out.push_str(&format!(
            "Behind a home router: also forward TCP and UDP {port} in the router to {here}."
        ));
    } else {
        out.push_str(
            "Give this machine a fixed address in the router, so the invite links stay right.",
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, TlsMode};
    use crate::db::tests::TempDir;

    fn answer(path: &Path, text: &str) -> (Result<(), String>, String) {
        let mut out = Vec::new();
        let result = write(path, &mut text.as_bytes(), &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    fn read(path: &Path) -> Config {
        toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn answers_become_a_config() {
        let dir = TempDir::new("setup");
        let path = dir.path().join("etc/hermes.toml");
        // Wrong answers are asked again.
        let (result, out) = answer(
            &path,
            "5\n3\nhttps://Chat.Example.org:7700\nhttps://Chat.Example.org/\nThe Den\n0\n7800\n",
        );
        result.unwrap();
        assert!(
            out.contains("Without the port") && out.contains("1 to 65535"),
            "{out}"
        );
        assert!(out.contains("http://127.0.0.1:7800"), "{out}");
        let config = read(&path);
        assert_eq!(config.instance.public_host, "chat.example.org");
        assert_eq!((config.public_port(), config.voice_port()), (443, 7800));
        assert_eq!(config.tls.mode, TlsMode::Off);
        assert_eq!(config.instance.name, "The Den");
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("# shown in clients")
        );

        // Again, with the file there: other settings stay, and a copy is kept.
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            text.replace("max_upload_mb = 25", "max_upload_mb = 99"),
        )
        .unwrap();
        answer(&path, "3\nchat.example.org\n\n\n").0.unwrap();
        let config = read(&path);
        assert_eq!(
            (config.storage.max_upload_mb, config.network.port),
            (99, 7700)
        );
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            2
        );
    }

    #[test]
    fn stopping_halfway_changes_nothing() {
        let dir = TempDir::new("setup-stop");
        let path = dir.path().join("hermes.toml");
        assert!(answer(&path, "2\nchat.example.org\n").0.is_err());
        assert!(!path.exists());
        // An address that only works at home is not one for the internet.
        let (_, out) = answer(&path, "2\n192.168.1.5\n");
        assert!(out.contains("works only at home"), "{out}");
    }
}
