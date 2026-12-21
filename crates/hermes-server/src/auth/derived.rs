//! The sign-in secret clients make from a password (docs/e2ee.md, "Easy sign-in"). The server
//! only ever makes one itself for `user reset-password`, where it chooses the password.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hermes_proto::api::PasswordKdf;
use hermes_proto::e2ee::SIGN_IN_SECRET_INFO;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

fn mac(key: &[u8], data: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length works");
    for part in data {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// Settings with a new salt.
pub fn new_kdf() -> PasswordKdf {
    let mut salt = [0u8; 16];
    rand::fill(&mut salt);
    PasswordKdf::with_salt(STANDARD.encode(salt))
}

/// Settings for a name nobody has: always the same for one name, like real ones.
pub fn made_up_kdf(secret: &str, name: &str) -> PasswordKdf {
    let salt = mac(secret.as_bytes(), &[name.as_bytes()]);
    PasswordKdf::with_salt(STANDARD.encode(&salt[..16]))
}

/// What a client sends instead of `password`. Slow: call it on a blocking thread.
pub fn sign_in_secret(password: &str, kdf: &PasswordKdf) -> Result<String, String> {
    let salt = STANDARD.decode(&kdf.salt).map_err(|e| e.to_string())?;
    let params =
        Params::new(kdf.memory_kib, kdf.passes, kdf.lanes, Some(32)).map_err(|e| e.to_string())?;
    let mut root = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &salt, &mut root)
        .map_err(|e| e.to_string())?;
    // HKDF-SHA256 without a salt, one block.
    let extracted = mac(&[0u8; 32], &[&root]);
    Ok(STANDARD.encode(mac(&extracted, &[SIGN_IN_SECRET_INFO, &[1]])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn made_up_settings_look_real_and_stay() {
        let a = made_up_kdf("secret", "nobody");
        assert_eq!(a, made_up_kdf("secret", "nobody"));
        assert_ne!(a.salt, made_up_kdf("secret", "somebody").salt);
        assert_ne!(a.salt, made_up_kdf("other", "nobody").salt);
        assert_eq!(a.salt.len(), new_kdf().salt.len());
        assert!(a.is_acceptable() && new_kdf().is_acceptable());
    }
}
