//! Email addresses, on servers that use them: confirming one, and setting a new password with a
//! mailed code. That resets the sign-in only; what opens the messages is not the server's.

use hermes_proto::api::{EmailCodeRequest, EmailMode, ResetPasswordRequest, ResetRequest};
use hermes_proto::compat::{features, has_feature};

use crate::address::HostPort;
use crate::core::Result;
use crate::key_backup::derive;
use crate::password;
use crate::rest::Rest;
use crate::{Core, CoreError};

impl Core {
    /// Whether `inst`'s server uses email.
    pub fn email_mode(&self, inst: &str) -> EmailMode {
        self.store()
            .instance(inst)
            .and_then(|s| s.instance.as_ref())
            .map_or(EmailMode::Off, |i| i.email)
    }

    /// Mails a code to register with ([`Core::register_with`]).
    pub async fn mail_register_code(
        &self,
        host: &HostPort,
        email: &str,
        invite: Option<&str>,
    ) -> Result<()> {
        self.check_trusted(host).await?;
        let req = EmailCodeRequest {
            email: email.trim().to_owned(),
            invite_code: invite.map(str::to_owned),
        };
        Ok(Rest::new(host, self.trust(host))?
            .mail_register_code(&req)
            .await?)
    }

    /// Asks for a code to set a new password with. The server does not say whether there is
    /// such an account.
    pub async fn ask_password_reset(&self, host: &HostPort, login: &str) -> Result<()> {
        self.check_trusted(host).await?;
        let req = ResetRequest {
            login: login.trim().to_owned(),
        };
        Ok(Rest::new(host, self.trust(host))?
            .ask_password_reset(&req)
            .await?)
    }

    /// Sets a new password with a mailed code; the name to sign in with. All devices of the
    /// account are signed out, and one that still has its keys locks them again later.
    pub async fn finish_password_reset(
        &self,
        host: &HostPort,
        code: &str,
        new: &str,
        totp: Option<&str>,
    ) -> Result<String> {
        let info = self.check_trusted(host).await?;
        let (new_password, kdf) = if has_feature(&info.features, features::EASY_SIGN_IN) {
            if password::strength(new, "") == password::Strength::Weak {
                return Err(CoreError::Refused(password::TOO_WEAK.to_owned()));
            }
            let kdf = password::new_kdf();
            let secret = derive(new, &kdf).await?.sign_in.to_string();
            (secret, Some(kdf))
        } else {
            (new.to_owned(), None)
        };
        let req = ResetPasswordRequest {
            code: code.trim().to_owned(),
            new_password,
            kdf,
            totp: totp.map(|t| t.trim().to_owned()),
        };
        let done = Rest::new(host, self.trust(host))?
            .finish_password_reset(&req)
            .await?;
        Ok(done.username)
    }

    /// Mails a code to a new address for my account.
    pub async fn set_email(&self, inst: &str, email: &str, password: &str) -> Result<()> {
        let password = self.sign_in_secret(inst, password).await?;
        let email = email.trim().to_owned();
        Ok(self.rest(inst)?.set_email(email, password).await?)
    }

    pub async fn remove_email(&self, inst: &str, password: &str) -> Result<()> {
        let password = self.sign_in_secret(inst, password).await?;
        Ok(self.rest(inst)?.remove_email(password).await?)
    }
}
