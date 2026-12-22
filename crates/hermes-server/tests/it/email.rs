//! Email addresses: confirming one, registering with one, and setting a new password by mail.

use hermes_server::config::{Config, EmailMode, RegistrationMode, SmtpSecurity};
use serde_json::{Value, json};

use crate::common::mail::{Encryption, MailServer};
use crate::common::{PASSWORD, TestServer, start_with};

const SETTINGS: &str = "/admin/settings";

fn configure(config: &mut Config, mail: &MailServer, mode: EmailMode) {
    config.email.mode = mode;
    config.email.smtp_host = "127.0.0.1".into();
    config.email.smtp_port = mail.port;
    config.email.smtp_security = SmtpSecurity::None;
    config.email.from = "Hermes <no-reply@example.org>".into();
}

/// A server that uses email, and its owner's token.
async fn with_mail(name: &str, mode: EmailMode) -> (TestServer, MailServer, String) {
    let mail = MailServer::start(Encryption::None, None).await;
    let server = start_with(name, RegistrationMode::Open, |state| {
        configure(state.config_mut(), &mail, mode);
    })
    .await;
    let (owner, _, _) = server.owner().await;
    (server, mail, owner)
}

impl TestServer {
    /// Confirms `address` for the account of `token` with the `n`th mail.
    async fn confirm_email(&self, mail: &MailServer, n: usize, token: &str, address: &str) {
        let body = json!({ "email": address, "password": PASSWORD });
        self.post("/users/@me/email", Some(token), body).await.ok();
        let code = mail.mail(n).await.code(None);
        self.post(
            "/users/@me/email/confirm",
            Some(token),
            json!({ "code": code }),
        )
        .await
        .ok();
    }

    async fn reset(&self, code: &str, password: &str) -> crate::common::Res {
        let body = json!({ "code": code, "new_password": password });
        self.post("/auth/reset/finish", None, body).await
    }
}

#[tokio::test]
async fn a_server_without_email_has_none_of_it() {
    let (server, mail, owner) = with_mail("email-off", EmailMode::Off).await;
    let public = server.get("/instance", None).await.ok();
    assert_eq!(public["email"], "off");
    let address = json!({ "email": "a@example.org", "password": PASSWORD });
    server
        .post("/users/@me/email", Some(&owner), address.clone())
        .await
        .err(404, "NOT_FOUND");
    server
        .post("/auth/email-code", None, address)
        .await
        .err(404, "NOT_FOUND");
    server
        .post("/auth/reset", None, json!({ "login": "owner" }))
        .await
        .err(404, "NOT_FOUND");
    server.login("owner", PASSWORD).await.ok();
    assert!(mail.mails().is_empty());
}

#[tokio::test]
async fn an_address_counts_once_its_code_came_back() {
    let (server, mail, _) = with_mail("email-confirm", EmailMode::Optional).await;
    let (alice, alice_id) = server.register("alice", None).await;
    let (bob, _) = server.register("bob", None).await;
    let path = "/users/@me/email";
    for (body, status) in [
        (
            json!({ "email": "a@example.org", "password": "wrong horse" }),
            401,
        ),
        (json!({ "email": "a@localhost", "password": PASSWORD }), 400),
        (
            json!({ "email": "a@example.org\r\nBcc: b@example.org", "password": PASSWORD }),
            400,
        ),
    ] {
        let res = server.post(path, Some(&alice), body).await;
        assert_eq!(res.status.as_u16(), status, "{}", res.body);
    }
    assert!(mail.mails().is_empty());

    let body = json!({ "email": "Alice@Example.org", "password": PASSWORD });
    server.post(path, Some(&alice), body).await.ok();
    let first = mail.mail(1).await;
    assert_eq!(first.to, "RCPT TO:<alice@example.org>");
    assert_eq!(first.from, "MAIL FROM:<no-reply@example.org>");
    assert!(first.text.contains("From: Hermes <no-reply@example.org>\n"));
    let none = json!({ "email": null });
    assert_eq!(server.get(path, Some(&alice)).await.ok(), none);

    // Only for whom it was mailed, and only once.
    let code = json!({ "code": first.code(None).to_lowercase() });
    let confirm = "/users/@me/email/confirm";
    let as_bob = server.post(confirm, Some(&bob), code.clone()).await;
    as_bob.err(401, "INVALID_CREDENTIALS");
    let now = server.post(confirm, Some(&alice), code.clone()).await.ok();
    assert_eq!(now["email"], "alice@example.org");
    let again = server.post(confirm, Some(&alice), code).await;
    again.err(401, "INVALID_CREDENTIALS");

    // Admins see it, others do not.
    let admin = server.login("owner", PASSWORD).await.ok();
    let admin = admin["token"].as_str().unwrap().to_owned();
    let seen = server
        .get(&format!("/admin/users/{alice_id}/detail"), Some(&admin))
        .await
        .ok();
    assert_eq!(seen["email"], "alice@example.org");
    let profile = server.get(&format!("/users/{alice_id}"), Some(&bob)).await;
    assert!(!profile.body.to_string().contains("example.org"));

    // A new sign-in is told, to the address, without the password or a code.
    server.login("alice", PASSWORD).await.ok();
    let told = mail.mail(2).await;
    assert!(told.text.contains("Laptop"), "{}", told.text);

    // Taking it off tells the old address.
    let body = json!({ "password": PASSWORD });
    server
        .post("/users/@me/email/remove", Some(&alice), body)
        .await
        .ok();
    assert_eq!(server.get(path, Some(&alice)).await.ok(), none);
    assert_eq!(mail.mail(3).await.to, "RCPT TO:<alice@example.org>");
}

#[tokio::test]
async fn required_counts_only_after_a_test_mail() {
    let (server, mail, owner) = with_mail("email-required", EmailMode::Optional).await;
    let require = json!({ "values": { "email.mode": "required" } });
    let early = server.patch(SETTINGS, Some(&owner), require.clone()).await;
    assert_eq!(early.status.as_u16(), 400, "{}", early.body);
    let test = "/admin/email/test";
    let refused = server
        .post(test, Some(&owner), json!({ "email": "nobody@example.org" }))
        .await;
    assert_eq!(refused.status.as_u16(), 400);
    assert!(refused.body.to_string().contains("no such person"));
    let early = server.patch(SETTINGS, Some(&owner), require.clone()).await;
    assert_eq!(early.status.as_u16(), 400, "a failed mail does not count");
    let to = json!({ "email": "owner@example.org" });
    server.post(test, Some(&owner), to).await.ok();
    server.patch(SETTINGS, Some(&owner), require).await.ok();
    let public = server.get("/instance", None).await.ok();
    assert_eq!(public["email"], "required");

    // Nobody registers without one now.
    let without = server.register_raw("alice", None).await;
    assert_eq!(without.status.as_u16(), 400, "{}", without.body);
    let ask = json!({ "email": "alice@example.org" });
    server.post("/auth/email-code", None, ask).await.ok();
    let code = mail.mail(2).await.code(None);
    let register = |name: &str, email: &str, code: &str| {
        json!({ "username": name, "password": PASSWORD, "device_name": "PC",
                "email": email, "email_code": code })
    };
    let other = register("alice", "other@example.org", &code);
    let res = server.post("/auth/register", None, other).await;
    assert_eq!(res.status.as_u16(), 400, "a code is for its address");
    let right = register("alice", "alice@example.org", &code);
    let made = server.post("/auth/register", None, right).await.ok();
    let alice = made["token"].as_str().unwrap();
    let mine = server.get("/users/@me/email", Some(alice)).await.ok();
    assert_eq!(mine["email"], "alice@example.org");
    let again = register("alice2", "alice@example.org", &code);
    let res = server.post("/auth/register", None, again).await;
    assert_eq!(res.status.as_u16(), 400, "a code works once");
    server
        .post(
            "/users/@me/email/remove",
            Some(alice),
            json!({ "password": PASSWORD }),
        )
        .await
        .err(403, "MISSING_PERMISSION");
}

/// A config file that says "required" before any mail was sent must not lock everyone out.
#[tokio::test]
async fn required_in_the_file_waits_for_a_test_mail() {
    let (server, _mail, owner) = with_mail("email-required-file", EmailMode::Required).await;
    assert_eq!(
        server.get("/instance", None).await.ok()["email"],
        "optional"
    );
    server.register("alice", None).await;
    let to = json!({ "email": "owner@example.org" });
    server
        .post("/admin/email/test", Some(&owner), to)
        .await
        .ok();
    assert_eq!(
        server.get("/instance", None).await.ok()["email"],
        "required"
    );
}

#[tokio::test]
async fn a_mailed_code_sets_a_new_password_once() {
    let (server, mail, _) = with_mail("email-reset", EmailMode::Optional).await;
    let (alice, alice_id) = server.register("alice", None).await;
    server
        .confirm_email(&mail, 1, &alice, "alice@example.org")
        .await;
    server
        .sql(&format!(
            "INSERT INTO key_backups (user_id, version, data, password_lock, updated_at)
             VALUES ({alice_id}, 1, 'sealed', 'lock', 0)"
        ))
        .await;

    // The answer is the same for someone who is not there.
    for login in ["nobody", "nobody@example.net", "owner"] {
        let res = server
            .post("/auth/reset", None, json!({ "login": login }))
            .await;
        assert_eq!((res.status.as_u16(), res.body), (204, Value::Null));
    }
    let ask = json!({ "login": "alice@example.org" });
    server.post("/auth/reset", None, ask).await.ok();
    let old = mail.mail(2).await;
    assert_eq!(old.to, "RCPT TO:<alice@example.org>");
    let old = old.code(None);
    // Asking again changes nothing: a stranger could keep doing it.
    let handle = server.get("/users/@me", Some(&alice)).await.ok();
    let handle = format!("alice#{}", handle["discriminator"].as_str().unwrap());
    let ask = json!({ "login": handle });
    server.post("/auth/reset", None, ask).await.ok();
    let code = mail.mail(3).await.code(Some(&handle));
    let res = server.reset("ABCD-EFGH-JKLM", "battery staple").await;
    res.err(401, "INVALID_CREDENTIALS");
    let short = server.reset(&code, "x").await;
    assert_eq!(short.status.as_u16(), 400, "and the code still works");
    server.get("/users/@me", Some(&alice)).await.ok();

    let done = server.reset(&old, "battery staple").await.ok();
    assert_eq!(done["username"], handle);
    // Every device is signed out, the old password is gone, and so is its lock on the keys.
    server
        .get("/users/@me", Some(&alice))
        .await
        .err(401, "UNAUTHORIZED");
    let old_password = server.login("alice", PASSWORD).await;
    old_password.err(401, "INVALID_CREDENTIALS");
    let locks: (Option<String>, bool) =
        sqlx::query_as("SELECT password_lock, relock FROM key_backups")
            .fetch_one(&server.state.db.read)
            .await
            .unwrap();
    assert_eq!(locks, (None, true));
    server.login("alice", "battery staple").await.ok();
    for used in [&old, &code] {
        let again = server.reset(used, "another staple").await;
        again.err(401, "INVALID_CREDENTIALS");
    }
}

#[tokio::test]
async fn an_old_code_does_not_work() {
    let (server, mail, _) = with_mail("email-expired", EmailMode::Optional).await;
    let (alice, _) = server.register("alice", None).await;
    server
        .confirm_email(&mail, 1, &alice, "alice@example.org")
        .await;
    let ask = json!({ "login": "alice" });
    server.post("/auth/reset", None, ask).await.ok();
    let code = mail.mail(2).await.code(None);
    server
        .sql("UPDATE email_codes SET expires_at = expires_at - 1800001")
        .await;
    let res = server.reset(&code, "battery staple").await;
    res.err(401, "INVALID_CREDENTIALS");
    server.login("alice", PASSWORD).await.ok();
}

#[tokio::test]
async fn two_factor_guards_the_reset_too() {
    let (server, mail, _) = with_mail("email-2fa", EmailMode::Optional).await;
    let (alice, _) = server.register("alice", None).await;
    server
        .confirm_email(&mail, 1, &alice, "alice@example.org")
        .await;
    let begun = server
        .post(
            "/users/@me/2fa/begin",
            Some(&alice),
            json!({ "password": PASSWORD }),
        )
        .await
        .ok();
    let secret = begun["secret"].as_str().unwrap();
    server
        .sql(&format!(
            "UPDATE users SET totp_secret = '{secret}', totp_pending = NULL WHERE email IS NOT NULL"
        ))
        .await;
    let ask = json!({ "login": "alice" });
    server.post("/auth/reset", None, ask).await.ok();
    let code = mail.mail(2).await.code(None);
    let res = server.reset(&code, "battery staple").await;
    res.err(401, "TWO_FACTOR_REQUIRED");
    let with = |totp: &str| json!({ "code": code, "new_password": "battery staple", "totp": totp });
    let finish = "/auth/reset/finish";
    let res = server.post(finish, None, with("nope")).await;
    res.err(401, "INVALID_CREDENTIALS");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let totp = hermes_server::auth::totp::code_at_time(secret, now).unwrap();
    server.post(finish, None, with(&totp)).await.ok();
}

/// Asking for resets again and again neither hides a sign-in nor cancels the owner's code.
#[tokio::test]
async fn a_stranger_asking_for_resets_changes_nothing() {
    let (server, mail, _) = with_mail("email-stranger", EmailMode::Optional).await;
    let (alice, _) = server.register("alice", None).await;
    server
        .confirm_email(&mail, 1, &alice, "alice@example.org")
        .await;
    let ask = || server.post("/auth/reset", None, json!({ "login": "alice" }));
    ask().await.ok();
    let code = mail.mail(2).await.code(None);
    for _ in 0..12 {
        ask().await.ok();
    }
    mail.mail(7).await;
    server.login("alice", PASSWORD).await.ok();
    assert!(mail.mail(8).await.text.contains("Someone signed in"));
    server.reset(&code, "battery staple").await.ok();
}

/// Whoever reads the mail still has the authenticator's code to guess: not without end.
#[tokio::test]
async fn guesses_at_the_second_factor_run_out() {
    let (server, mail, _) = with_mail("email-2fa-guess", EmailMode::Optional).await;
    let (alice, _) = server.register("alice", None).await;
    server
        .confirm_email(&mail, 1, &alice, "alice@example.org")
        .await;
    server
        .sql("UPDATE users SET totp_secret = 'GEZDGNBVGY3TQOJQ' WHERE email IS NOT NULL")
        .await;
    let ask = json!({ "login": "alice" });
    server.post("/auth/reset", None, ask).await.ok();
    let code = mail.mail(2).await.code(None);
    let mut config = (*server.state.config()).clone();
    config.limits.login_attempts_per_minute = 2;
    server.state.set_config(config);
    let mut last = 0;
    for _ in 0..6 {
        let body = json!({ "code": code, "new_password": "battery staple", "totp": "nope" });
        let res = server.post("/auth/reset/finish", None, body).await;
        last = res.status.as_u16();
    }
    assert_eq!(last, 429);
}

#[tokio::test]
async fn a_mail_server_that_is_down_is_said() {
    let (server, mut mail, owner) = with_mail("email-down", EmailMode::Optional).await;
    let (alice, _) = server.register("alice", None).await;
    server
        .confirm_email(&mail, 1, &alice, "alice@example.org")
        .await;
    mail.stop();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let to = json!({ "email": "owner@example.org" });
    let res = server.post("/admin/email/test", Some(&owner), to).await;
    assert_eq!(res.status.as_u16(), 400, "{}", res.body);
    let new = json!({ "email": "new@example.org", "password": PASSWORD });
    let res = server.post("/users/@me/email", Some(&alice), new).await;
    assert_eq!(res.status.as_u16(), 400, "{}", res.body);
    // The old address stays, signing in works, and a reset does not tell.
    let mine = server.get("/users/@me/email", Some(&alice)).await.ok();
    assert_eq!(mine["email"], "alice@example.org");
    server.login("alice", PASSWORD).await.ok();
    let ask = json!({ "login": "alice" });
    let res = server.post("/auth/reset", None, ask).await;
    assert_eq!(res.status.as_u16(), 204);
}

#[tokio::test]
async fn one_address_does_not_get_mail_without_end() {
    let (server, mail, owner) = with_mail("email-flood", EmailMode::Optional).await;
    let mut refused = 0;
    for _ in 0..8 {
        let to = json!({ "email": "owner@example.org" });
        let res = server.post("/admin/email/test", Some(&owner), to).await;
        refused += u32::from(!res.status.is_success());
    }
    assert_eq!((mail.mails().len(), refused), (6, 2));
}

#[tokio::test]
async fn the_connection_is_encrypted_and_the_certificate_checked() {
    let dir = crate::common::TempDir::new("email-tls-files");
    for (name, encryption, security) in [
        ("email-tls", Encryption::Tls, SmtpSecurity::Tls),
        (
            "email-starttls",
            Encryption::Starttls,
            SmtpSecurity::Starttls,
        ),
    ] {
        let ca = dir.path().join(format!("{name}.pem"));
        let password = dir.path().join("password");
        std::fs::write(&password, "s3cret\n").unwrap();
        let mail = MailServer::start(encryption, Some(&ca)).await;
        let server = start_with(name, RegistrationMode::Open, |state| {
            let config = state.config_mut();
            configure(config, &mail, EmailMode::Optional);
            config.email.smtp_security = security;
            config.email.smtp_user = "hermes".into();
            config.email.smtp_password_file = password.clone();
            config.email.ca_file = ca.clone();
        })
        .await;
        let (owner, _, _) = server.owner().await;
        let to = json!({ "email": "owner@example.org" });
        let test = "/admin/email/test";
        server.post(test, Some(&owner), to.clone()).await.ok();
        let got = mail.mail(1).await;
        assert!(got.encrypted);
        // base64 of "\0hermes\0s3cret"
        assert_eq!(
            got.sign_in.as_deref(),
            Some("AUTH PLAIN AGhlcm1lcwBzM2NyZXQ=")
        );

        // A certificate of someone else: no mail, and no password said.
        let other = dir.path().join("other.pem");
        let _other = MailServer::start(encryption, Some(&other)).await;
        let mut config = (*server.state.config()).clone();
        config.email.ca_file = other;
        server.state.set_config(config);
        let res = server.post(test, Some(&owner), to).await;
        assert_eq!(res.status.as_u16(), 400, "{}", res.body);
        assert_eq!(mail.mails().len(), 1);
    }
}
