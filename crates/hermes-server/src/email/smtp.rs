//! Hands one mail to the provider's SMTP server (RFC 5321): as much of the protocol as that
//! takes. The connection is encrypted and the certificate checked, or the mail does not go out;
//! only a mail server on this very machine may be spoken to in clear.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite,
    AsyncWriteExt as _, BufReader,
};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::config::{EmailConfig, SmtpSecurity};

/// For all of it: the servers of some providers let a client wait on purpose.
const PATIENCE: Duration = Duration::from_secs(60);
/// The longest reply that is read.
const REPLY_LIMIT: u64 = 16 * 1024;

/// Where systems keep the certificate authorities they trust.
const CA_FILES: [&str; 4] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

struct Connection {
    stream: BufReader<Box<dyn Stream>>,
}

/// A server's answer: its code and its lines.
struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    fn expect(self, code: u16, doing: &str) -> Result<Reply, String> {
        if self.code == code {
            return Ok(self);
        }
        let said = self.lines.join(" ");
        Err(format!(
            "the mail server refused {doing}: {} {said}",
            self.code
        ))
    }

    /// Whether the server offers `extension` (after EHLO), and what it says with it.
    fn offers(&self, extension: &str) -> Option<String> {
        self.lines.iter().skip(1).find_map(|line| {
            let line = line.to_ascii_uppercase();
            let (name, rest) = line.split_once(' ').unwrap_or((&line, ""));
            (name == extension).then(|| rest.to_owned())
        })
    }
}

async fn read_reply(from: &mut (impl AsyncBufRead + Unpin)) -> Result<Reply, String> {
    let mut lines = Vec::new();
    let mut from = from.take(REPLY_LIMIT);
    loop {
        let mut line = Vec::new();
        let n = from
            .read_until(b'\n', &mut line)
            .await
            .map_err(|e| format!("the mail server went away: {e}"))?;
        if n == 0 || !line.ends_with(b"\n") {
            return Err("the mail server went away".into());
        }
        let line = String::from_utf8_lossy(&line).trim_end().to_owned();
        let code = line.get(..3).and_then(|c| c.parse::<u16>().ok());
        let Some(code) = code else {
            return Err("that is not a mail server".into());
        };
        let more = line.as_bytes().get(3) == Some(&b'-');
        lines.push(line.get(4..).unwrap_or_default().to_owned());
        if !more {
            return Ok(Reply { code, lines });
        }
    }
}

impl Connection {
    fn new(stream: impl Stream + 'static) -> Connection {
        Connection {
            stream: BufReader::new(Box::new(stream)),
        }
    }

    async fn reply(&mut self) -> Result<Reply, String> {
        read_reply(&mut self.stream).await
    }

    async fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        let gone = |e: std::io::Error| format!("the mail server went away: {e}");
        self.stream.write_all(bytes).await.map_err(gone)?;
        self.stream.flush().await.map_err(gone)
    }

    async fn say(&mut self, line: &str) -> Result<Reply, String> {
        debug_assert!(!line.contains(['\r', '\n']));
        self.send(format!("{line}\r\n").as_bytes()).await?;
        self.reply().await
    }

    async fn hello(&mut self, me: &str) -> Result<Reply, String> {
        self.say(&format!("EHLO {me}")).await?.expect(250, "EHLO")
    }

    async fn encrypt(self, host: &str, ca_file: &Path) -> Result<Connection, String> {
        // Anything said before the handshake could have been put there by someone else.
        if !self.stream.buffer().is_empty() {
            return Err("the mail server spoke out of turn".into());
        }
        let connector = TlsConnector::from(tls_config(ca_file)?);
        let name = ServerName::try_from(host.to_owned())
            .map_err(|_| format!("{host} is not a host name"))?;
        let stream = connector
            .connect(name, self.stream.into_inner())
            .await
            .map_err(|e| format!("no encrypted connection to {host}: {e}"))?;
        Ok(Connection::new(stream))
    }

    async fn sign_in(&mut self, offered: &str, user: &str, password: &str) -> Result<(), String> {
        let b64 = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
        let ways: Vec<&str> = offered.split_whitespace().collect();
        if ways.contains(&"PLAIN") {
            let secret = b64(&format!("\0{user}\0{password}"));
            self.say(&format!("AUTH PLAIN {secret}")).await?
        } else if ways.contains(&"LOGIN") {
            self.say("AUTH LOGIN").await?.expect(334, "the sign-in")?;
            self.say(&b64(user)).await?.expect(334, "the user name")?;
            self.say(&b64(password)).await?
        } else {
            return Err("the mail server takes no password".into());
        }
        .expect(235, "the user name and password")
        .map(drop)
    }
}

fn tls_config(ca_file: &Path) -> Result<Arc<rustls::ClientConfig>, String> {
    let path = if ca_file.as_os_str().is_empty() {
        CA_FILES
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
            .ok_or("no certificate authorities found on this system: set email.ca_file")?
    } else {
        ca_file.to_owned()
    };
    let mut roots = rustls::RootCertStore::empty();
    let certificates = CertificateDer::pem_file_iter(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .filter_map(Result::ok);
    roots.add_parsable_certificates(certificates);
    if roots.is_empty() {
        return Err(format!("{} holds no certificates", path.display()));
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// The message as it goes over the wire: lines end in CRLF, one that starts with a dot gets a
/// second one, and a lone dot ends it.
fn data(message: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + 64);
    for line in message.lines() {
        if line.starts_with('.') {
            out.push(b'.');
        }
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

/// Sends `message` from and to these plain addresses, introducing itself as `me`.
pub async fn send(
    config: &EmailConfig,
    me: &str,
    from: &str,
    to: &str,
    message: &str,
) -> Result<(), String> {
    tokio::time::timeout(PATIENCE, deliver(config, me, from, to, message))
        .await
        .map_err(|_| "the mail server did not answer in time".to_owned())?
}

async fn deliver(
    config: &EmailConfig,
    me: &str,
    from: &str,
    to: &str,
    message: &str,
) -> Result<(), String> {
    let host = config.smtp_host.trim();
    let stream = TcpStream::connect((host, config.smtp_port))
        .await
        .map_err(|e| format!("{host}:{} cannot be reached: {e}", config.smtp_port))?;
    let mut server = Connection::new(stream);
    if config.smtp_security == SmtpSecurity::Tls {
        server = server.encrypt(host, &config.ca_file).await?;
    }
    server.reply().await?.expect(220, "the connection")?;
    let mut offers = server.hello(me).await?;
    if config.smtp_security == SmtpSecurity::Starttls {
        server.say("STARTTLS").await?.expect(220, "to encrypt")?;
        server = server.encrypt(host, &config.ca_file).await?;
        // What it said in clear does not count.
        offers = server.hello(me).await?;
    }
    if !config.smtp_user.is_empty() {
        let file = &config.smtp_password_file;
        let password = tokio::fs::read_to_string(file)
            .await
            .map_err(|e| format!("email.smtp_password_file: {e}"))?;
        let offered = offers.offers("AUTH").unwrap_or_default();
        server
            .sign_in(
                &offered,
                &config.smtp_user,
                password.trim_end_matches(['\r', '\n']),
            )
            .await?;
    }
    let from = format!("MAIL FROM:<{from}>");
    server.say(&from).await?.expect(250, "the sender")?;
    let to = format!("RCPT TO:<{to}>");
    server.say(&to).await?.expect(250, "the address")?;
    server.say("DATA").await?.expect(354, "the mail")?;
    server.send(&data(message)).await?;
    server.reply().await?.expect(250, "the mail")?;
    // It has the mail; how it says goodbye does not matter.
    let _ = server.send(b"QUIT\r\n").await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dot_does_not_end_the_mail_early() {
        assert_eq!(data("a\n.\n.b\n"), b"a\r\n..\r\n..b\r\n.\r\n");
    }

    #[tokio::test]
    async fn replies_can_have_several_lines() {
        let mut said = &b"250-mail.example.org\r\n250-AUTH PLAIN LOGIN\r\n250 SIZE 1\r\n"[..];
        let reply = read_reply(&mut said).await.unwrap();
        assert_eq!((reply.code, reply.lines.len()), (250, 3));
        assert_eq!(reply.offers("AUTH").as_deref(), Some("PLAIN LOGIN"));
        assert_eq!(reply.offers("STARTTLS"), None);
        for bad in ["", "250-only", "hello\r\n", "250-a\r\n"] {
            assert!(read_reply(&mut bad.as_bytes()).await.is_err(), "{bad}");
        }
    }
}
