//! What a password is turned into before anything leaves this device (docs/e2ee.md, "Easy
//! sign-in"), and how good a password is.

use argon2::{Algorithm, Argon2, Params, Version};
use hermes_proto::api::PasswordKdf;
use hermes_proto::e2ee::{SIGN_IN_SECRET_INFO, UNLOCK_SECRET_INFO};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::e2ee::{b64, random, unb64};

/// Opens the account key's password lock. Never sent anywhere.
#[derive(Clone)]
pub struct UnlockSecret(pub(crate) Zeroizing<[u8; 32]>);

/// The two secrets made from one password.
pub struct Secrets {
    /// Sent wherever the server asks for the password.
    pub sign_in: Zeroizing<String>,
    pub unlock: UnlockSecret,
}

/// Settings for a new or changed password.
pub fn new_kdf() -> PasswordKdf {
    PasswordKdf::with_salt(b64(&random::<16>()))
}

/// Turns `password` into its secrets. Slow on purpose (a tenth of a second and 64 MiB). An error
/// for settings no honest server gives.
pub async fn derive(password: &str, kdf: &PasswordKdf) -> Result<Secrets, String> {
    let (password, kdf) = (Zeroizing::new(password.to_owned()), kdf.clone());
    tokio::task::spawn_blocking(move || derive_now(&password, &kdf))
        .await
        .map_err(|err| err.to_string())?
}

fn derive_now(password: &str, kdf: &PasswordKdf) -> Result<Secrets, String> {
    if !kdf.is_acceptable() {
        return Err("the server asks for unsafe password settings, so nothing was sent".into());
    }
    let salt = unb64(&kdf.salt).map_err(|err| err.to_string())?;
    let params =
        Params::new(kdf.memory_kib, kdf.passes, kdf.lanes, Some(32)).map_err(|e| e.to_string())?;
    let mut root = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &salt, root.as_mut())
        .map_err(|err| err.to_string())?;
    let split = |info: &[u8]| {
        let mut out = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(None, root.as_ref())
            .expand(info, out.as_mut())
            .expect("32 bytes is a valid length");
        out
    };
    Ok(Secrets {
        sign_in: Zeroizing::new(b64(split(SIGN_IN_SECRET_INFO).as_ref())),
        unlock: UnlockSecret(split(UNLOCK_SECRET_INFO)),
    })
}

/// How long a password would hold against someone guessing with the server's data in hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Strength {
    /// Refused: the messages would be locked with next to nothing.
    Weak,
    Fair,
    Strong,
}

pub const TOO_WEAK: &str = "Choose a stronger password: it also locks your messages. A few \
     unrelated words work well.";

/// Parts so common that guessing starts with them: each counts as one character.
const COMMON: &[&str] = &[
    "password", "passwort", "salasana", "qwerty", "qwertz", "azerty", "hermes", "letmein",
    "welcome", "admin", "iloveyou", "dragon", "monkey", "football", "baseball", "master",
    "sunshine", "princess", "shadow", "superman", "trustno",
];

/// A rough estimate, on the careful side for short passwords.
pub fn strength(password: &str, username: &str) -> Strength {
    let mut text = password.to_lowercase();
    let name = username.to_lowercase();
    for part in COMMON
        .iter()
        .copied()
        .chain((name.chars().count() >= 3).then_some(name.as_str()))
    {
        text = text.replace(part, "*");
    }
    let mut pool = 0u32;
    for (has, size) in [
        (password.chars().any(|c| c.is_ascii_lowercase()), 26),
        (password.chars().any(|c| c.is_ascii_uppercase()), 26),
        (password.chars().any(|c| c.is_ascii_digit()), 10),
        (
            password
                .chars()
                .any(|c| c.is_ascii() && !c.is_ascii_alphanumeric()),
            20,
        ),
        (!password.is_ascii(), 60),
    ] {
        pool += if has { size } else { 0 };
    }
    // A repeated character, or the next one in a row (abc, 321), adds little.
    let mut before: Option<char> = None;
    let mut length = 0.0f32;
    for c in text.chars() {
        let close = before.is_some_and(|b| (b as i64 - c as i64).abs() <= 1);
        length += if close { 0.25 } else { 1.0 };
        before = Some(c);
    }
    let bits = length * (pool.max(1) as f32).log2();
    match bits {
        b if b < 42.0 => Strength::Weak,
        b if b < 65.0 => Strength::Fair,
        _ => Strength::Strong,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_server_makes_the_same_sign_in_secret() {
        let kdf = new_kdf();
        let mine = derive("correct horse", &kdf).await.unwrap();
        let theirs = hermes_server::auth::derived::sign_in_secret("correct horse", &kdf).unwrap();
        assert_eq!(*mine.sign_in, theirs);
        assert_eq!(mine.sign_in.len(), 44);
        assert_ne!(*mine.sign_in, b64(mine.unlock.0.as_ref()));
        let other = derive("correct horse", &new_kdf()).await.unwrap();
        assert_ne!(*mine.sign_in, *other.sign_in);
    }

    #[tokio::test]
    async fn weak_or_absurd_settings_are_refused() {
        let good = new_kdf();
        for bad in [
            PasswordKdf {
                memory_kib: 1024,
                ..good.clone()
            },
            PasswordKdf {
                passes: 1,
                ..good.clone()
            },
            PasswordKdf {
                memory_kib: u32::MAX,
                ..good.clone()
            },
            PasswordKdf {
                salt: String::new(),
                ..good.clone()
            },
        ] {
            assert!(derive("correct horse", &bad).await.is_err(), "{bad:?}");
        }
    }

    #[test]
    fn strength_of_passwords() {
        for weak in [
            "",
            "12345678",
            "password1",
            "hunter22",
            "aaaaaaaaaaaaaaaa",
            "senko2026!",
        ] {
            assert_eq!(strength(weak, "senko"), Strength::Weak, "{weak}");
        }
        for fair in ["correct horse", "xK9#mQ2v"] {
            assert!(strength(fair, "senko") >= Strength::Fair, "{fair}");
        }
        assert_eq!(
            strength("correct horse battery staple", "senko"),
            Strength::Strong
        );
    }
}
