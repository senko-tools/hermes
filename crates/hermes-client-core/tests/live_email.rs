//! A password set anew by mail, with real clients: what it opens and what it does not.

mod common;

use common::wait_status;
use hermes_client_core::address::{HostPort, InviteLink};
use hermes_client_core::gateway::ConnStatus;
use hermes_client_core::proto::api::EmailMode;
use hermes_server::config::SmtpSecurity;
use hermes_server::testing::mail::{Encryption, MailServer};
use hermes_server::testing::spawn;

#[tokio::test]
async fn a_new_password_by_mail_signs_in_with_a_new_secret() {
    let mail = MailServer::start(Encryption::None, None).await;
    let server = spawn("client-email", false, |config| {
        config.email.mode = EmailMode::Optional;
        config.email.smtp_host = "127.0.0.1".into();
        config.email.smtp_port = mail.port;
        config.email.smtp_security = SmtpSecurity::None;
        config.email.from = "no-reply@example.org".into();
    })
    .await;
    let host = HostPort::parse(&server.host()).unwrap();
    let link = InviteLink::parse(&server.link).unwrap();
    let (invite, fingerprint) = (link.code, link.fingerprint.unwrap());
    let (core, mut events) = common::core();
    core.trust_fingerprint(&host, fingerprint).unwrap();
    let address = "fox@example.org";
    core.mail_register_code(&host, address, Some(&invite))
        .await
        .unwrap();
    let code = mail.mail(1).await.code(None);
    let inst = core
        .register_with(
            &host,
            "fox",
            "correct horse battery",
            Some(&invite),
            true,
            Some((address, &code)),
        )
        .await
        .unwrap();
    wait_status(&mut events, &inst, ConnStatus::Connected).await;
    assert_eq!(core.email_mode(&inst), EmailMode::Optional);
    let mine = core.rest(&inst).unwrap().email().await.unwrap();
    assert_eq!(mine.email.as_deref(), Some(address));

    let (other, _others) = common::core();
    other.trust_fingerprint(&host, fingerprint).unwrap();
    other.ask_password_reset(&host, address).await.unwrap();
    let code = mail.mail(2).await.code(None);
    let weak = other.finish_password_reset(&host, &code, "fox", None).await;
    assert!(weak.is_err());
    let name = other
        .finish_password_reset(&host, &code, "staple of the kitchen", None)
        .await
        .unwrap();
    assert_eq!(name, "fox");
    // The password itself never went to the server, so it signs in only as a secret.
    let sent = other.login(&host, &name, "correct horse battery").await;
    assert!(sent.is_err(), "the old one is gone");
    let new = other
        .login(&host, &name, "staple of the kitchen")
        .await
        .unwrap();
    // It opens the account, not the sealed keys: the old lock went, and nothing opens them.
    let kept = other.rest(&new).unwrap().key_backup().await.unwrap();
    let locks = kept.and_then(|b| b.locks);
    assert!(locks.is_none_or(|l| l.password.is_none()));
}
