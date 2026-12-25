//! What a host should know about their server: can people reach it, does the certificate last,
//! is there room and a backup. For `hermes-server doctor` and the app's Administration page;
//! everything found comes with what to do about it.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use hermes_proto::api::{EmailMode, HealthCheck, HealthLevel};
use rustls::pki_types::{CertificateDer, ServerName};
use sqlx::SqlitePool;

use crate::cli::healthcheck;
use crate::config::{Config, RegistrationMode, TlsMode};
use crate::time::{SECOND_MS, format_date, now_ms};

/// Written by `hermes-server backup` into the data folder: when the last one was made.
pub const BACKUP_MARK: &str = "last-backup";

/// How long one attempt to reach something may take.
const PATIENCE: Duration = Duration::from_secs(5);
const DAY_MS: i64 = 24 * 60 * 60 * SECOND_MS;
const MB: u64 = 1024 * 1024;

fn good(about: &str, text: impl Into<String>) -> HealthCheck {
    HealthCheck {
        level: HealthLevel::Good,
        about: about.into(),
        text: text.into(),
        fix: String::new(),
    }
}

fn advice(about: &str, text: impl Into<String>, fix: impl Into<String>) -> HealthCheck {
    HealthCheck {
        level: HealthLevel::Advice,
        fix: fix.into(),
        ..good(about, text)
    }
}

fn problem(about: &str, text: impl Into<String>, fix: impl Into<String>) -> HealthCheck {
    HealthCheck {
        level: HealthLevel::Problem,
        ..advice(about, text, fix)
    }
}

/// Every check. `running`: the server answers on this machine, so it can be tried from outside.
pub async fn run(config: &Config, db: Option<&SqlitePool>, running: bool) -> Vec<HealthCheck> {
    let (reach, email, database) = tokio::join!(
        reachable(config, running),
        email(config, db),
        database(config, db)
    );
    let mut out = reach;
    out.extend(email);
    out.extend(room(&config.storage.data_dir).await);
    out.extend(database);
    out.push(last_backup(&config.storage.data_dir, now_ms()));
    if config.registration.mode == RegistrationMode::Open {
        out.push(advice(
            "Registration",
            "Anyone who knows the address can make an account.",
            "Choose \"Invite only\" in Settings, Administration, unless that is what you want.",
        ));
    }
    out
}

/// The address of this machine that talks to the internet. Nothing is sent.
fn own_address(v6: bool) -> Option<IpAddr> {
    let (from, to) = match v6 {
        true => ("[::]:0", "[2001:db8::1]:9"),
        false => ("0.0.0.0:0", "192.0.2.1:9"),
    };
    let socket = std::net::UdpSocket::bind(from).ok()?;
    socket.connect(to).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn in_container() -> bool {
    ["/.dockerenv", "/run/.containerenv"]
        .iter()
        .any(|file| std::path::Path::new(file).exists())
}

/// The address people in the same home network reach this machine at.
pub fn home_address() -> Option<IpAddr> {
    own_address(false)
}

/// Only inside a home or company network.
pub fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            // 100.64/10: many homes behind one address (and Tailscale).
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

async fn reachable(config: &Config, running: bool) -> Vec<HealthCheck> {
    const ADDRESS: &str = "Address";
    let mut out = Vec::new();
    let host = config.instance.public_host.trim();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        out.push(problem(
            ADDRESS,
            "No address is set, so invite links don't work for other people.",
            "Set instance.public_host in hermes.toml to your domain or IP address, or run \
             `hermes-server setup`.",
        ));
        out.extend(certificate_file(config));
        return out;
    }
    let looked_up = tokio::time::timeout(PATIENCE, tokio::net::lookup_host((host, 0))).await;
    let ips: Vec<IpAddr> = match looked_up {
        Ok(Ok(found)) => found.map(|a| a.ip().to_canonical()).collect(),
        Ok(Err(_)) | Err(_) => Vec::new(),
    };
    let Some(&first) = ips.first() else {
        out.push(problem(
            ADDRESS,
            format!("{host} leads nowhere: no address was found for that name."),
            "Add an A record (and AAAA for IPv6) for it where the domain is managed, with this \
             server's public address. New records can take an hour to show.",
        ));
        out.extend(certificate_file(config));
        return out;
    };
    let own = [own_address(false), own_address(true)];
    let behind_router = own[0].is_none_or(is_private);
    if is_private(first) {
        out.push(advice(
            ADDRESS,
            match host.parse::<IpAddr>() {
                Ok(_) => format!("{host} works only inside your own network."),
                Err(_) => format!("{host} is {first}, which works only inside your own network."),
            },
            "That is fine for a home server. For people elsewhere: \
             https://github.com/senko-tools/hermes/blob/main/docs/home-network.md",
        ));
    } else if own.contains(&Some(first)) {
        out.push(good(
            ADDRESS,
            format!("{host} leads to this machine ({first})."),
        ));
    } else if behind_router {
        out.push(good(
            ADDRESS,
            format!("{host} is {first}. This machine is behind a router."),
        ));
    } else {
        out.push(advice(
            ADDRESS,
            format!("{host} is {first}, which is not an address of this machine."),
            "If a service such as Cloudflare stands in between, voice does not go through it. \
             Otherwise, change the DNS record.",
        ));
    }
    if config.tls.mode == TlsMode::Off && config.network.trusted_proxies.is_empty() {
        out.push(advice(
            "Web server",
            "network.trusted_proxies is empty, so everyone seems to come from one address and \
             shares its limits.",
            "Put the web server's address there, such as [\"127.0.0.1\", \"::1\"].",
        ));
    }
    if !running {
        out.extend(certificate_file(config));
        return out;
    }

    let nat = if behind_router {
        " Some routers don't let machines at home use the public address: try from a phone on \
         mobile data before changing anything."
    } else {
        ""
    };
    // Without a web server in front, "off" is spoken plainly.
    let plain = config.tls.mode == TlsMode::Off && config.public_port() == config.network.port;
    let web = SocketAddr::new(first, config.public_port());
    let (seen, voice) = tokio::join!(
        healthcheck::answers(web, (!plain).then_some(host)),
        voice_answers(SocketAddr::new(first, config.voice_port())),
    );
    match seen {
        Ok(cert) => {
            out.push(good("Reaching it", format!("Hermes answers at {web}.")));
            match cert {
                Some(cert) if config.tls.mode != TlsMode::SelfSigned => {
                    out.push(certificate(&cert, host, now_ms()));
                }
                _ => {}
            }
        }
        Err(why) => {
            let fix = match config.tls.mode {
                TlsMode::Off => format!(
                    "Look whether the web server passes {host} on to port {}.{nat}",
                    config.network.port
                ),
                _ => format!(
                    "Open TCP port {} in the firewall{}.{nat}",
                    config.public_port(),
                    forward(behind_router, config.network.port),
                ),
            };
            let text = format!("Hermes runs, but not at its public address: {why}.");
            out.push(match behind_router {
                true => advice("Reaching it", text, fix),
                false => problem("Reaching it", text, fix),
            });
            out.extend(certificate_file(config));
        }
    }
    if config.voice.enabled {
        let port = config.voice_port();
        out.push(match voice {
            Ok(()) => good("Voice", format!("Voice answers at UDP port {port}.")),
            Err(why) => {
                let text = format!("Voice does not answer at UDP port {port}: {why}.");
                let inside = config.network.bind.addrs().iter().all(IpAddr::is_loopback);
                let fix = match inside {
                    true => "network.bind lets only this machine in, and voice goes around the \
                             web server: remove it, and keep the TCP port closed in the firewall."
                        .to_owned(),
                    false => format!(
                        "Open UDP port {port} in the firewall, it is separate from TCP{}.{nat}",
                        forward(behind_router, config.network.port),
                    ),
                };
                match behind_router && !inside {
                    true => advice("Voice", text, fix),
                    false => problem("Voice", text, fix),
                }
            }
        });
    }
    out
}

fn forward(behind_router: bool, port: u16) -> String {
    match (behind_router, home_address()) {
        // In a container it is the container's own address, which no router knows.
        (true, Some(_)) if in_container() => {
            format!(", and forward it in the router to this computer, port {port}")
        }
        (true, Some(ip)) => format!(", and forward it in the router to {ip}, port {port}"),
        _ => String::new(),
    }
}

/// Whether the voice endpoint shakes hands at `addr`.
async fn voice_answers(addr: SocketAddr) -> Result<(), String> {
    let mut crypto = healthcheck::client_config()?;
    crypto.alpn_protocols = vec![hermes_proto::voice::ALPN.to_vec()];
    let crypto =
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).map_err(|e| e.to_string())?;
    let from = match addr {
        SocketAddr::V4(_) => "0.0.0.0:0",
        SocketAddr::V6(_) => "[::]:0",
    };
    let endpoint =
        quinn::Endpoint::client(from.parse().expect("an address")).map_err(|e| e.to_string())?;
    let connecting = endpoint
        .connect_with(quinn::ClientConfig::new(Arc::new(crypto)), addr, "hermes")
        .map_err(|e| e.to_string())?;
    match tokio::time::timeout(PATIENCE, connecting).await {
        Ok(Ok(conn)) => {
            conn.close(0u32.into(), b"checked");
            Ok(())
        }
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err("no answer".into()),
    }
}

/// The certificate from its file, when it could not be seen over the network.
fn certificate_file(config: &Config) -> Option<HealthCheck> {
    if config.tls.mode != TlsMode::Files {
        return None;
    }
    let host = config.instance.public_host.trim();
    Some(match crate::tls::first_certificate(&config.tls.cert_file) {
        Ok(cert) => certificate(&cert, host, now_ms()),
        Err(err) => problem(
            CERTIFICATE,
            format!("It can't be read: {err}."),
            "Check tls.cert_file, and that Hermes may read it.",
        ),
    })
}

const CERTIFICATE: &str = "Certificate";

/// Whether `cert` is for `host`, and for how long.
fn certificate(cert: &CertificateDer<'_>, host: &str, now: i64) -> HealthCheck {
    const RENEW: &str = "Renew it (with Let's Encrypt: `sudo certbot renew`).";
    let named = rustls::server::ParsedCertificate::try_from(cert)
        .ok()
        .zip(ServerName::try_from(host.to_owned()).ok())
        .is_some_and(|(cert, name)| rustls::client::verify_server_name(&cert, &name).is_ok());
    let Some(until) = not_after(cert) else {
        return advice(
            CERTIFICATE,
            "Its end date can't be read.",
            "Look at it yourself.",
        );
    };
    let date = format_date(until);
    if until <= now {
        problem(CERTIFICATE, format!("It ran out on {date}."), RENEW)
    } else if !named {
        problem(
            CERTIFICATE,
            format!("It is not for {host}, so the app refuses it."),
            "Get one for that name, or set instance.public_host to the name it is for.",
        )
    } else if until - now < 14 * DAY_MS {
        advice(CERTIFICATE, format!("It runs out on {date}."), RENEW)
    } else {
        good(CERTIFICATE, format!("Good until {date}."))
    }
}

/// The end of a certificate's validity, in ms since 1970. Only as much of the format (DER,
/// RFC 5280) is read as that takes.
fn not_after(cert: &[u8]) -> Option<i64> {
    /// The first item of `data`: its tag, what is in it, and what follows.
    fn item(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (&tag, rest) = data.split_first()?;
        let (&len, rest) = rest.split_first()?;
        let (len, rest) = match len {
            0..=0x7f => (usize::from(len), rest),
            0x81..=0x84 => {
                let (bytes, rest) = rest.split_at_checked(usize::from(len & 0x7f))?;
                let len = bytes.iter().fold(0usize, |n, b| (n << 8) | usize::from(*b));
                (len, rest)
            }
            _ => return None,
        };
        let (inside, rest) = rest.split_at_checked(len)?;
        Some((tag, inside, rest))
    }
    let (_, cert, _) = item(cert)?;
    let (_, mut fields, _) = item(cert)?;
    if fields.first() == Some(&0xa0) {
        fields = item(fields)?.2; // version
    }
    for _ in 0..3 {
        fields = item(fields)?.2; // serial, signature algorithm, issuer
    }
    let (_, validity, _) = item(fields)?;
    let (tag, text, _) = item(item(validity)?.2)?;
    let text = std::str::from_utf8(text).ok()?;
    let year_digits = if tag == 0x17 { 2 } else { 4 };
    let number = |from: usize, len: usize| text.get(from..from + len)?.parse::<i64>().ok();
    let year = match (year_digits, number(0, year_digits)?) {
        (2, y @ 0..50) => 2000 + y,
        (2, y) => 1900 + y,
        (_, y) => y,
    };
    let at = |n: usize| number(year_digits + 2 * n, 2);
    let (month, day) = (at(0)?, at(1)?);
    // Days since 1970 (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + at(2)? * 3600 + at(3)? * 60 + at(4)?) * SECOND_MS)
}

async fn email(config: &Config, db: Option<&SqlitePool>) -> Option<HealthCheck> {
    const EMAIL: &str = "Email";
    let email = &config.email;
    if email.mode == EmailMode::Off {
        return None;
    }
    if !email.smtp_user.is_empty()
        && let Err(err) = std::fs::File::open(&email.smtp_password_file)
    {
        return Some(problem(
            EMAIL,
            format!("The password file can't be read: {err}."),
            "Check email.smtp_password_file, and that Hermes may read it.",
        ));
    }
    let at = (email.smtp_host.trim(), email.smtp_port);
    let reached = tokio::time::timeout(PATIENCE, tokio::net::TcpStream::connect(at)).await;
    let why = match reached {
        Ok(Ok(_)) => None,
        Ok(Err(err)) => Some(err.to_string()),
        Err(_) => Some("no answer".into()),
    };
    if let Some(why) = why {
        return Some(problem(
            EMAIL,
            format!("The mail server {}:{} can't be reached: {why}.", at.0, at.1),
            "Check email.smtp_host and smtp_port. Some hosts block mail ports until you ask.",
        ));
    }
    let tested = match db {
        Some(db) => crate::email::load_tested(db).await.ok().flatten(),
        None => None,
    };
    Some(if tested == Some(crate::email::setup(config)) {
        good(EMAIL, "The mail server answers, and a test mail went out.")
    } else {
        advice(
            EMAIL,
            "The mail server answers, but no test mail was sent with these settings.",
            "Send one in Settings, Administration, Email.",
        )
    })
}

/// Free space where the data is. `df` knows; where there is none (Windows, the Docker image)
/// nothing is said.
async fn room(data_dir: &Path) -> Option<HealthCheck> {
    const DISK: &str = "Disk";
    let mut df = std::process::Command::new("df");
    df.arg("-Pk").arg(data_dir);
    let asked = tokio::task::spawn_blocking(move || df.output());
    let output = tokio::time::timeout(PATIENCE, asked)
        .await
        .ok()?
        .ok()?
        .ok()?;
    let free_mb = df_free_kb(&String::from_utf8_lossy(&output.stdout))? / 1024;
    Some(match free_mb {
        0..500 => problem(
            DISK,
            format!("Only {free_mb} MB are free. Without space no message can be saved."),
            "Free some, or limit files in Settings, Administration (total storage).",
        ),
        500..2048 => advice(
            DISK,
            format!("{free_mb} MB are free."),
            "Limit what files may take up in Settings, Administration (total storage).",
        ),
        _ => good(DISK, format!("{} GB are free.", free_mb / 1024)),
    })
}

fn df_free_kb(text: &str) -> Option<u64> {
    text.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok()
}

async fn database(config: &Config, db: Option<&SqlitePool>) -> Option<HealthCheck> {
    let db = db?;
    let free: i64 = sqlx::query_scalar("PRAGMA freelist_count")
        .fetch_one(db)
        .await
        .ok()?;
    let page: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(db)
        .await
        .ok()?;
    let empty = u64::try_from(free * page).ok()?;
    let size = crate::db::database_size(&config.storage.data_dir);
    Some(if empty > 100 * MB && empty > size / 4 {
        advice(
            "Database",
            format!("{} MB of its {} MB are empty.", empty / MB, size / MB),
            "To shrink it: stop the server, then `hermes-server backup small.db` and \
             `hermes-server restore small.db`.",
        )
    } else {
        good("Database", format!("{} MB.", (size / MB).max(1)))
    })
}

fn last_backup(data_dir: &Path, now: i64) -> HealthCheck {
    const BACKUP: &str = "Backup";
    const FIX: &str = "Run `hermes-server backup <file>` every night, and copy the files folder \
                       and the config too. The Linux installer sets that up.";
    let made = std::fs::metadata(data_dir.join(BACKUP_MARK))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);
    match made {
        None => advice(BACKUP, "No backup was made with Hermes so far.", FIX),
        Some(at) if now - at > 3 * DAY_MS => {
            let text = format!("The last one is from {}.", format_date(at));
            advice(BACKUP, text, FIX)
        }
        Some(at) => good(BACKUP, format!("The last one is from {}.", format_date(at))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::TempDir;

    fn cert(from: (i32, u8, u8), to: (i32, u8, u8)) -> CertificateDer<'static> {
        let mut params = rcgen::CertificateParams::new(vec!["chat.example.org".into()]).unwrap();
        params.not_before = rcgen::date_time_ymd(from.0, from.1, from.2);
        params.not_after = rcgen::date_time_ymd(to.0, to.1, to.2);
        let key = rcgen::KeyPair::generate().unwrap();
        params.self_signed(&key).unwrap().der().clone()
    }

    #[test]
    fn certificates_end_and_have_a_name() {
        const DAY: i64 = 86_400 * SECOND_MS;
        // 2026-12-25.
        let now = 20_812 * DAY;
        let level = |to, host| certificate(&cert((2020, 1, 1), to), host, now).level;
        assert_eq!(not_after(&cert((2020, 1, 1), (2026, 12, 25))), Some(now));
        assert_eq!(
            not_after(&cert((2020, 1, 1), (2060, 3, 1))),
            Some(32_932 * DAY)
        );
        let host = "chat.example.org";
        assert_eq!(level((2027, 6, 1), host), HealthLevel::Good);
        assert_eq!(level((2027, 1, 2), host), HealthLevel::Advice);
        assert_eq!(level((2026, 12, 24), host), HealthLevel::Problem);
        assert_eq!(
            level((2027, 6, 1), "other.example.org"),
            HealthLevel::Problem
        );
        assert_eq!(not_after(b"\x30\x82\xff"), None);
    }

    #[test]
    fn free_space_is_read_from_df() {
        let text = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                    /dev/sda1 41152736 9000000 30000000 24% /\n";
        assert_eq!(df_free_kb(text), Some(30_000_000));
        assert_eq!(df_free_kb("df: no such file"), None);
    }

    #[test]
    fn backups_get_old() {
        let dir = TempDir::new("backup-mark");
        let now = now_ms();
        assert_eq!(last_backup(dir.path(), now).level, HealthLevel::Advice);
        std::fs::write(dir.path().join(BACKUP_MARK), "").unwrap();
        assert_eq!(last_backup(dir.path(), now).level, HealthLevel::Good);
        assert_eq!(
            last_backup(dir.path(), now + 4 * DAY_MS).level,
            HealthLevel::Advice
        );
    }

    #[tokio::test]
    async fn an_address_that_leads_nowhere_is_a_problem() {
        let mut config = Config::default();
        let about = |found: Vec<HealthCheck>| (found[0].level, found[0].text.clone());
        assert_eq!(
            about(reachable(&config, false).await).0,
            HealthLevel::Problem
        );
        config.instance.public_host = "nowhere.invalid".into();
        let (level, text) = about(reachable(&config, false).await);
        assert_eq!(level, HealthLevel::Problem);
        assert!(text.contains("leads nowhere"), "{text}");
        config.instance.public_host = "192.168.1.5".into();
        assert_eq!(
            about(reachable(&config, false).await).0,
            HealthLevel::Advice
        );
    }
}
