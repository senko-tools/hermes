//! The one line a bot's program signs in with. Whoever has it is the bot.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use hermes_proto::id::Id;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::address::{Fingerprint, HostPort};

const PREFIX: &str = "hermes-bot-";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotKey {
    pub server: HostPort,
    /// The certificate of a server that made its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Fingerprint>,
    pub bot: Id,
    pub token: String,
    /// [`crate::e2ee::Identity::to_secret`].
    pub secret: String,
}

impl BotKey {
    pub fn to_line(&self) -> Zeroizing<String> {
        let json = Zeroizing::new(serde_json::to_vec(self).unwrap_or_default());
        Zeroizing::new(format!("{PREFIX}{}", B64.encode(json.as_slice())))
    }

    /// `None` when it is not a whole bot key.
    pub fn parse(line: &str) -> Option<BotKey> {
        let json = Zeroizing::new(B64.decode(line.trim().strip_prefix(PREFIX)?).ok()?);
        serde_json::from_slice(&json).ok()
    }
}

/// Never shows the secrets, wherever it is printed.
impl fmt::Debug for BotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotKey")
            .field("server", &self.server)
            .field("bot", &self.bot)
            .finish_non_exhaustive()
    }
}

impl Drop for BotKey {
    fn drop(&mut self) {
        self.token.zeroize();
        self.secret.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_read_back_and_never_printed() {
        let key = BotKey {
            server: HostPort::parse("chat.example.org").unwrap(),
            pin: Some(Fingerprint([3; 32])),
            bot: Id(7),
            token: "hms_secret-token".into(),
            secret: "secret-key".into(),
        };
        let line = key.to_line();
        assert_eq!(BotKey::parse(&format!(" {}\n", *line)).as_ref(), Some(&key));
        assert!(!format!("{key:?}").contains("secret"));
        for bad in ["", "hms_x", "hermes-bot-", &line[..line.len() - 9]] {
            assert_eq!(BotKey::parse(bad), None, "{bad:?}");
        }
    }
}
