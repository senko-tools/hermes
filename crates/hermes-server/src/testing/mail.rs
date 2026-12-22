//! A mail server that keeps what it is given, for tests. The server's own tests include this
//! file by its path, so it uses nothing else of the crate.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

#[derive(Debug, Clone)]
pub struct Mail {
    pub from: String,
    pub to: String,
    /// With its headers; soft line breaks are undone.
    pub text: String,
    /// Whether it came over an encrypted connection.
    pub encrypted: bool,
    /// What was said to sign in, still in base64.
    pub sign_in: Option<String>,
}

impl Mail {
    /// The first code in it, or the one of `account`.
    pub fn code(&self, account: Option<&str>) -> String {
        let line = self
            .text
            .lines()
            .find(|line| match account {
                Some(name) => line.starts_with(&format!("Code for {name}: ")),
                None => line.starts_with("Your code: ") || line.starts_with("Code for "),
            })
            .unwrap_or_else(|| panic!("no code in {}", self.text));
        line.rsplit(' ').next().unwrap_or_default().to_owned()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Encryption {
    None,
    Starttls,
    Tls,
}

pub struct MailServer {
    pub port: u16,
    mails: Arc<Mutex<Vec<Mail>>>,
    stop: Option<oneshot::Sender<()>>,
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

impl MailServer {
    /// Encrypted ones write the certificate to trust to `ca_file`.
    pub async fn start(encryption: Encryption, ca_file: Option<&Path>) -> MailServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let port = listener.local_addr().expect("bound").port();
        let acceptor = ca_file.map(|file| {
            let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])
                .expect("a certificate");
            std::fs::write(file, made.cert.pem()).expect("write the certificate");
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(made.signing_key.serialize_der());
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("versions")
                .with_no_client_auth()
                .with_single_cert(vec![made.cert.der().clone()], key.into())
                .expect("the certificate fits");
            TlsAcceptor::from(Arc::new(config))
        });
        let mails = Arc::new(Mutex::new(Vec::new()));
        let kept = mails.clone();
        let (stop, mut stopped) = oneshot::channel();
        tokio::spawn(async move {
            loop {
                let stream = tokio::select! {
                    _ = &mut stopped => return,
                    Ok((stream, _)) = listener.accept() => stream,
                };
                let (kept, acceptor) = (kept.clone(), acceptor.clone());
                tokio::spawn(async move {
                    let stream: Box<dyn Stream> = match (&acceptor, encryption) {
                        (Some(tls), Encryption::Tls) => match tls.accept(stream).await {
                            Ok(stream) => Box::new(stream),
                            Err(_) => return,
                        },
                        _ => Box::new(stream),
                    };
                    let _ = talk(stream, encryption, acceptor, &kept).await;
                });
            }
        });
        MailServer {
            port,
            mails,
            stop: Some(stop),
        }
    }

    pub fn mails(&self) -> Vec<Mail> {
        let mails = self.mails.lock().unwrap_or_else(PoisonError::into_inner);
        mails.clone()
    }

    /// The `n`th mail (from 1), once it is there.
    pub async fn mail(&self, n: usize) -> Mail {
        for _ in 0..500 {
            if let Some(mail) = self.mails().get(n - 1) {
                return mail.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("mail {n} never came: {:?}", self.mails());
    }

    /// Takes no more connections.
    pub fn stop(&mut self) {
        drop(self.stop.take());
    }
}

async fn talk(
    stream: Box<dyn Stream>,
    encryption: Encryption,
    acceptor: Option<TlsAcceptor>,
    mails: &Mutex<Vec<Mail>>,
) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut mail = Mail {
        from: String::new(),
        to: String::new(),
        text: String::new(),
        encrypted: encryption == Encryption::Tls,
        sign_in: None,
    };
    stream.write_all(b"220 fake ESMTP\r\n").await?;
    loop {
        stream.flush().await?;
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let line = line.trim_end();
        let answer = match line.split(' ').next().unwrap_or_default() {
            "EHLO" if encryption == Encryption::Starttls && !mail.encrypted => {
                "250-fake\r\n250 STARTTLS"
            }
            "EHLO" => "250-fake\r\n250-AUTH LOGIN PLAIN\r\n250 8BITMIME",
            "STARTTLS" => {
                stream.write_all(b"220 go on\r\n").await?;
                stream.flush().await?;
                let tls = acceptor.clone().expect("a certificate");
                let inner: Box<dyn Stream> = Box::new(tls.accept(stream.into_inner()).await?);
                stream = BufReader::new(inner);
                mail.encrypted = true;
                continue;
            }
            "AUTH" => {
                mail.sign_in = Some(line.to_owned());
                "235 welcome"
            }
            "MAIL" => {
                mail.from = line.to_owned();
                "250 ok"
            }
            "RCPT" if line.contains("nobody@") => "550 no such person",
            "RCPT" => {
                mail.to = line.to_owned();
                "250 ok"
            }
            "DATA" => {
                stream.write_all(b"354 go on\r\n").await?;
                stream.flush().await?;
                let mut text = String::new();
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).await? == 0 {
                        return Ok(());
                    }
                    if line == ".\r\n" {
                        break;
                    }
                    let line = line.trim_end();
                    text.push_str(line.strip_prefix('.').unwrap_or(line));
                    text.push('\n');
                }
                mail.text = text.replace("=\n", "").replace("=3D", "=");
                let mut mails = mails.lock().unwrap_or_else(PoisonError::into_inner);
                mails.push(mail.clone());
                "250 queued"
            }
            "QUIT" => return Ok(()),
            _ => "502 what?",
        };
        stream.write_all(answer.as_bytes()).await?;
        stream.write_all(b"\r\n").await?;
    }
}
