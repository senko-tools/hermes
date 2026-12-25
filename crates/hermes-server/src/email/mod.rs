//! Email, for servers that turn it on ([`crate::config::EmailConfig`]): to confirm an address,
//! to set a new password when the old one is forgotten, and to tell of a new sign-in. A mail
//! never holds a message, a name from a chat or a preview, and nothing in it is a link.
//!
//! It resets the sign-in only. Messages stay locked: what opens them is not on the server.

pub mod smtp;

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use hermes_proto::api::EmailMode;

use crate::config::Config;
use crate::logging::AUTH;
use crate::state::AppState;
use crate::time::{HOUR_MS, format_date, now_ms};

/// Mails of one kind to one address an hour. By kind, so that nobody can use up the news of a
/// sign-in by asking for resets first.
const PER_ADDRESS: u32 = 6;
/// Codes to register with, an hour, for one network: the server is not for mailing strangers.
const PER_NETWORK: u32 = 20;
const AN_HOUR: Duration = Duration::from_secs(60 * 60);
/// How long a mailed code works.
pub const CODE_MS: i64 = HOUR_MS / 2;
/// Under which a sent test mail is noted, with what it was sent with.
const TESTED: &str = "email_tested";

/// An address one can write to, in lower case. Plain ones only: what is allowed here can
/// neither end a line nor add another address.
pub fn address(typed: &str) -> Result<String, String> {
    const PROBLEM: &str = "is not an email address";
    let text = typed.trim().to_ascii_lowercase();
    let (name, domain) = text.rsplit_once('@').ok_or(PROBLEM)?;
    let part = |part: &str, also: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || also.contains(c))
    };
    let labels: Vec<&str> = domain.split('.').collect();
    let good = text.len() <= 254
        && name.len() <= 64
        && name.split('.').all(|p| part(p, "!#$%&'*+-/=?^_`{|}~"))
        && labels.len() >= 2
        && labels
            .iter()
            .all(|l| part(l, "-") && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-'));
    if good { Ok(text) } else { Err(PROBLEM.into()) }
}

/// `email.from`: `Name <address>` or just the address.
pub fn sender(from: &str) -> Result<(String, String), String> {
    match from
        .trim()
        .strip_suffix('>')
        .and_then(|f| f.split_once('<'))
    {
        Some((name, at)) => Ok((name.trim().trim_matches('"').to_owned(), address(at)?)),
        None => Ok((String::new(), address(from)?)),
    }
}

/// What a test mail was sent with: another server or sender has to be tested again.
pub(crate) fn setup(config: &Config) -> String {
    let email = &config.email;
    format!(
        "{}:{} {} {}",
        email.smtp_host, email.smtp_port, email.smtp_user, email.from
    )
}

/// What the server asks of people. "Required" counts only once a test mail went out: a mistake
/// in the settings must not keep everyone from making an account.
pub fn mode(state: &AppState) -> EmailMode {
    let config = state.config();
    match config.email.mode {
        EmailMode::Required if !is_tested(state, &config) => EmailMode::Optional,
        mode => mode,
    }
}

pub fn is_tested(state: &AppState, config: &Config) -> bool {
    let tested = state.email_tested.lock().unwrap_or_else(|e| e.into_inner());
    tested.as_deref() == Some(setup(config).as_str())
}

pub async fn load_tested(db: &sqlx::SqlitePool) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT value FROM instance_settings WHERE key = ?")
        .bind(TESTED)
        .fetch_optional(db)
        .await
}

/// Mails `to` as a test, and notes that it worked.
pub async fn test(state: &AppState, to: &str) -> Result<(), String> {
    let config = state.config();
    let body = "This is a test mail. If you can read it, this server can send email.";
    send(state, to, "Test mail", body).await?;
    let tested = setup(&config);
    crate::db::moderation::set_instance_setting(&state.db.write, TESTED, &tested)
        .await
        .map_err(|e| e.to_string())?;
    *state.email_tested.lock().unwrap_or_else(|e| e.into_inner()) = Some(tested);
    Ok(())
}

/// A code to mail: easy to read and type, and beyond guessing.
pub fn new_code() -> String {
    // 32 of them, without 0/O and 1/I.
    const LETTERS: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    let mut bytes = [0u8; 12];
    rand::fill(&mut bytes);
    let code: Vec<char> = bytes
        .iter()
        .map(|b| char::from(LETTERS[usize::from(b % 32)]))
        .collect();
    let parts: Vec<String> = code.chunks(4).map(|c| c.iter().collect()).collect();
    parts.join("-")
}

/// The hash a code is kept and found by, however it was typed.
pub fn code_hash(typed: &str) -> [u8; 32] {
    let code: String = typed
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_uppercase();
    crate::auth::token_hash(&code)
}

/// Counts a mail that someone without an account asked for, by where they are.
pub fn count_stranger(state: &AppState, ip: IpAddr) -> Result<(), Duration> {
    let network = match ip.to_canonical() {
        IpAddr::V4(ip) => ip.to_string(),
        // One line has all of a /64.
        IpAddr::V6(ip) => format!("{:x?}", &ip.segments()[..4]),
    };
    state
        .mail_limiter
        .check(&format!("from {network}"), PER_NETWORK, AN_HOUR)
}

/// Sends a mail now. The error is for the server's admins.
pub async fn send(state: &AppState, to: &str, subject: &str, body: &str) -> Result<(), String> {
    let config = state.config();
    if config.email.smtp_host.trim().is_empty() {
        return Err("the config file names no mail server (email.smtp_host)".into());
    }
    let (name, from) =
        sender(&config.email.from).map_err(|problem| format!("email.from {problem}"))?;
    state
        .mail_limiter
        .check(&format!("{subject}/{to}"), PER_ADDRESS, AN_HOUR)
        .map_err(|_| "this address got several mails already; try again later".to_owned())?;
    let instance = one_line(&config.instance.name);
    let name = if name.is_empty() { &instance } else { &name };
    let subject = format!("{instance}: {subject}");
    let body = format!(
        "{body}\n\nThis mail was sent by the Hermes server \"{instance}\". It never asks for your \
         password by email.\n"
    );
    let message = compose(name, &from, to, &subject, &body, now_ms());
    let host = config.instance.public_host.trim();
    let me = if address(&format!("a@{host}")).is_ok() {
        host
    } else {
        "localhost"
    };
    smtp::send(&config.email, me, &from, to, &message).await
}

/// Sends a mail nobody waits for: whoever asked is not to learn from how long it takes whether
/// there was anyone to write to.
pub fn send_later(state: &Arc<AppState>, to: String, subject: &'static str, body: String) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(err) = send(&state, &to, subject, &body).await {
            // Without the address: logs are read by more people than it is meant for.
            tracing::warn!(target: AUTH, "a mail ({subject}) was not sent: {err}");
        }
    });
}

fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The mail with its headers.
fn compose(name: &str, from: &str, to: &str, subject: &str, body: &str, now: i64) -> String {
    let domain = from.rsplit('@').next().unwrap_or_default();
    let id = crate::auth::new_token();
    let id: String = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(24)
        .collect();
    let mut mail = format!(
        "From: {} <{from}>\nTo: <{to}>\nSubject: {}\nDate: {}\nMessage-ID: <{id}@{domain}>\n\
         MIME-Version: 1.0\nContent-Type: text/plain; charset=utf-8\n\
         Content-Transfer-Encoding: quoted-printable\nAuto-Submitted: auto-generated\n\n",
        encoded(name),
        encoded(subject),
        rfc_date(now),
    );
    for line in body.lines() {
        mail.push_str(&quoted_printable(line));
        mail.push('\n');
    }
    mail
}

/// Text in a header: as it is, or as RFC 2047 words where it has more than plain letters.
fn encoded(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || " .:-!?'".contains(c);
    if text.chars().all(plain) && text.len() <= 200 {
        return text.to_owned();
    }
    let mut words = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        // A word is at most 75 characters long, with its frame.
        if word.len() + c.len_utf8() > 42 {
            words.push(std::mem::take(&mut word));
        }
        word.push(c);
    }
    words.push(word);
    let b64 = |w: &String| {
        let text = base64::engine::general_purpose::STANDARD.encode(w);
        format!("=?utf-8?B?{text}?=")
    };
    words.iter().map(b64).collect::<Vec<_>>().join("\n ")
}

/// One line of the body, in lines of at most 76 characters.
fn quoted_printable(line: &str) -> String {
    let mut out = String::new();
    let mut width = 0;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let last = i + 1 == bytes.len();
        let plain = matches!(b, b'!'..=b'<' | b'>'..=b'~') || (b == b' ' && !last);
        let piece = if plain {
            char::from(b).to_string()
        } else {
            format!("={b:02X}")
        };
        if width + piece.len() > 75 {
            out.push_str("=\n");
            width = 0;
        }
        width += piece.len();
        out.push_str(&piece);
    }
    out
}

/// `Tue, 22 Dec 2026 01:50:36 +0000`.
fn rfc_date(unix_ms: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let day = DAYS[usize::try_from(unix_ms.div_euclid(24 * HOUR_MS).rem_euclid(7)).unwrap_or(0)];
    let date = format_date(unix_ms);
    let mut parts = date.split('-');
    let year = parts.next().unwrap_or_default();
    let month: usize = parts.next().and_then(|m| m.parse().ok()).unwrap_or(1);
    let of_month = parts.next().unwrap_or_default();
    let secs = unix_ms.div_euclid(1000).rem_euclid(24 * 60 * 60);
    format!(
        "{day}, {of_month} {} {year} {:02}:{:02}:{:02} +0000",
        MONTHS[(month - 1) % 12],
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_addresses_count() {
        assert_eq!(address(" Fox@Example.org ").unwrap(), "fox@example.org");
        assert!(address("a.b+c@mail.example.co").is_ok());
        for bad in [
            "",
            "fox",
            "fox@",
            "@example.org",
            "fox@localhost",
            "fox@example..org",
            "fox@-a.org",
            "a b@example.org",
            "fox@example.org\r\nBcc: x@example.org",
            "fox@example.org>",
            "a,b@example.org",
            "\"a\"@example.org",
            "fóx@example.org",
        ] {
            assert!(address(bad).is_err(), "{bad:?}");
        }
        let named = sender("Hermes <no-reply@example.org>").unwrap();
        assert_eq!(named, ("Hermes".into(), "no-reply@example.org".into()));
        assert!(sender("Hermes <>").is_err());
    }

    #[test]
    fn codes_are_found_however_they_are_typed() {
        let code = new_code();
        assert_eq!(code.len(), 14, "{code}");
        assert_ne!(code, new_code());
        let sloppy = format!(" {} ", code.to_lowercase().replace('-', " "));
        assert_eq!(code_hash(&code), code_hash(&sloppy));
    }

    #[test]
    fn mails_are_well_formed() {
        let now = 1_797_904_236_000;
        let mail = compose(
            "Füchse",
            "a@example.org",
            "b@example.org",
            "Hi",
            "Süß =\n.",
            now,
        );
        let (head, body) = mail.split_once("\n\n").unwrap();
        assert!(head.starts_with("From: =?utf-8?B?RsO8Y2hzZQ==?= <a@example.org>\n"));
        assert!(
            head.contains("\nDate: Tue, 22 Dec 2026 01:50:36 +0000\n"),
            "{head}"
        );
        assert_eq!(body, "S=C3=BC=C3=9F =3D\n.\n");
        let long = quoted_printable(&"ü".repeat(60));
        assert!(long.lines().all(|l| l.len() <= 76));
        // A name cannot add a header.
        assert_eq!(one_line("a\r\nBcc: b"), "a Bcc: b");
        assert!(encoded(&"ü".repeat(200)).lines().all(|l| l.len() <= 76));
    }
}
