//! Moving an account's keys to another of its devices (docs/e2ee.md, "Keeping your keys"): the
//! bundle that moves, sealed with a recovery key or with the keys of a device link.
//!
//! - A **recovery key** is 32 random bytes shown as 52 letters and digits. The bundle is sealed
//!   with a key derived from it and kept on the server, which can't open it.
//! - A **device link** is a one-time Diffie-Hellman between the new device and one that has the
//!   keys. The new device commits to its key before it sees the other one, so nobody in between
//!   can choose keys that make the two six-digit numbers match; the person compares them before
//!   the keys go.

use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use hermes_proto::id::Id;
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

use crate::e2ee::{E2eeError, b64, random, unb64, unb64_array};

const RECOVERY_INFO: &[u8] = b"hermes-e2ee/v1/recovery";
const RECOVERY_AAD: &[u8] = b"hermes-e2ee/v1/recovery-bundle";
const LINK_KEY_INFO: &[u8] = b"hermes-e2ee/v1/link-key";
const LINK_NUMBER_INFO: &[u8] = b"hermes-e2ee/v1/link-number";
const LINK_AAD: &[u8] = b"hermes-e2ee/v1/link-bundle";
/// Crockford's base32: no I, L, O or U, so nothing reads as something else.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// The letters of a recovery key: 256 bits, 5 to a letter.
const RECOVERY_CHARS: usize = 52;

/// What moves between an account's devices: every device key it has had (so messages sealed
/// for any of them open), and the keys of its encrypted channels.
#[derive(Default, Serialize, Deserialize)]
pub struct KeyBundle {
    /// Whose keys: a bundle is only taken by the same account.
    pub user: Id,
    /// `Identity::to_secret` of each device key, the current one first.
    pub identities: Vec<String>,
    /// `(channel, epoch, key)`, keys as `e2ee::encode_key`.
    pub channel_keys: Vec<(Id, u32, String)>,
}

impl Drop for KeyBundle {
    fn drop(&mut self) {
        self.identities.iter_mut().for_each(Zeroize::zeroize);
        self.channel_keys
            .iter_mut()
            .for_each(|(_, _, key)| key.zeroize());
    }
}

impl KeyBundle {
    /// Whether everything in `other` is in here too.
    pub fn covers(&self, other: &KeyBundle) -> bool {
        let keys: std::collections::HashSet<(Id, u32)> =
            self.channel_keys.iter().map(|(c, e, _)| (*c, *e)).collect();
        other.identities.iter().all(|i| self.identities.contains(i))
            && other
                .channel_keys
                .iter()
                .all(|(c, e, _)| keys.contains(&(*c, *e)))
    }

    fn to_bytes(&self) -> Result<Zeroizing<Vec<u8>>, E2eeError> {
        serde_json::to_vec(self)
            .map(Zeroizing::new)
            .map_err(|_| E2eeError::Malformed)
    }

    fn from_bytes(bytes: &[u8], user: Id) -> Result<KeyBundle, E2eeError> {
        let bundle: KeyBundle = serde_json::from_slice(bytes).map_err(|_| E2eeError::Malformed)?;
        if bundle.user != user {
            return Err(E2eeError::Malformed);
        }
        Ok(bundle)
    }
}

fn seal(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Result<String, E2eeError> {
    let nonce: [u8; 24] = random();
    let sealed = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(&nonce.into(), Payload { msg: plain, aad })
        .map_err(|_| E2eeError::Malformed)?;
    Ok(b64(&[nonce.as_slice(), &sealed].concat()))
}

fn open(key: &[u8; 32], aad: &[u8], sealed: &str) -> Result<Zeroizing<Vec<u8>>, E2eeError> {
    let sealed = unb64(sealed)?;
    if sealed.len() < 24 {
        return Err(E2eeError::Malformed);
    }
    let (nonce, rest) = sealed.split_at(24);
    let nonce: [u8; 24] = nonce.try_into().map_err(|_| E2eeError::Malformed)?;
    XChaCha20Poly1305::new(&(*key).into())
        .decrypt(&nonce.into(), Payload { msg: rest, aad })
        .map(Zeroizing::new)
        .map_err(|_| E2eeError::Tampered)
}

fn derive(secret: &[u8], salt: &[u8], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(salt), secret)
        .expand(info, key.as_mut())
        .expect("32 bytes is a valid length");
    key
}

/// The account's own recovery key.
pub struct RecoveryKey(Zeroizing<[u8; 32]>);

impl RecoveryKey {
    pub fn generate() -> RecoveryKey {
        RecoveryKey(Zeroizing::new(random()))
    }

    /// As shown and typed: 13 groups of 4, `ABCD-EFGH-…`.
    pub fn to_text(&self) -> Zeroizing<String> {
        let mut out = Zeroizing::new(String::with_capacity(RECOVERY_CHARS + 12));
        let (mut acc, mut bits) = (0u32, 0u32);
        let mut n = 0;
        for &byte in self.0.iter() {
            acc = (acc << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                push_letter(&mut out, &mut n, ((acc >> bits) & 31) as usize);
            }
        }
        if bits > 0 {
            push_letter(&mut out, &mut n, ((acc << (5 - bits)) & 31) as usize);
        }
        acc.zeroize();
        out
    }

    /// Reads a typed key: any case, with or without dashes and spaces; O reads as 0 and I or L
    /// as 1. `None` if it is not a whole key.
    pub fn parse(text: &str) -> Option<RecoveryKey> {
        let mut key = Zeroizing::new([0u8; 32]);
        let (mut acc, mut bits, mut len, mut at) = (0u32, 0u32, 0usize, 0usize);
        for c in text.chars() {
            if c == '-' || c.is_whitespace() {
                continue;
            }
            let c = match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            let value = ALPHABET.iter().position(|&a| a == c as u8)? as u32;
            len += 1;
            acc = (acc << 5) | value;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                if at < 32 {
                    key[at] = (acc >> bits) as u8;
                }
                at += 1;
            }
        }
        // The last letter's spare bit must be 0: a typo there is not taken as the key.
        let whole = len == RECOVERY_CHARS && at == 32 && acc & ((1 << bits) - 1) == 0;
        acc.zeroize();
        whole.then_some(RecoveryKey(key))
    }

    fn key(&self, user: Id) -> Zeroizing<[u8; 32]> {
        derive(self.0.as_slice(), &user.0.to_be_bytes(), RECOVERY_INFO)
    }

    /// The bundle sealed for the server to keep.
    pub fn seal(&self, bundle: &KeyBundle) -> Result<String, E2eeError> {
        let aad = [RECOVERY_AAD, &bundle.user.0.to_be_bytes()].concat();
        seal(&self.key(bundle.user), &aad, &bundle.to_bytes()?)
    }

    /// Undoes [`Self::seal`]; `Tampered` for the wrong key.
    pub fn open(&self, user: Id, sealed: &str) -> Result<KeyBundle, E2eeError> {
        let aad = [RECOVERY_AAD, &user.0.to_be_bytes()].concat();
        KeyBundle::from_bytes(&open(&self.key(user), &aad, sealed)?, user)
    }
}

fn push_letter(out: &mut String, n: &mut usize, value: usize) {
    if *n > 0 && n.is_multiple_of(4) {
        out.push('-');
    }
    out.push(char::from(ALPHABET[value]));
    *n += 1;
}

/// One side of a device link: a one-time key pair.
pub struct LinkSide {
    secret: StaticSecret,
    public: [u8; 32],
}

impl Default for LinkSide {
    fn default() -> LinkSide {
        let secret = StaticSecret::from(random::<32>());
        let public = PublicKey::from(&secret).to_bytes();
        LinkSide { secret, public }
    }
}

/// What both sides agree on once they have each other's keys.
pub struct LinkAgreement {
    key: Zeroizing<[u8; 32]>,
    /// Six digits, shown as `123 456` on both devices.
    pub number: String,
}

impl LinkSide {
    pub fn public(&self) -> String {
        b64(&self.public)
    }

    /// What the asking device sends first: a hash of its key, not the key.
    pub fn commitment(&self) -> String {
        commitment_of(&self.public)
    }

    /// With the other side's key. `asking`: this is the device that asked; the order of the
    /// keys in the derivation is the same on both sides either way.
    pub fn agree(&self, other: &str, asking: bool, link: Id) -> Result<LinkAgreement, E2eeError> {
        let other: [u8; 32] = unb64_array(other)?;
        let shared = self.secret.diffie_hellman(&PublicKey::from(other));
        if !shared.was_contributory() {
            return Err(E2eeError::Tampered);
        }
        let (new, old) = if asking {
            (self.public, other)
        } else {
            (other, self.public)
        };
        let salt = [link.0.to_be_bytes().as_slice(), &new, &old].concat();
        let key = derive(shared.as_bytes(), &salt, LINK_KEY_INFO);
        let digits = derive(shared.as_bytes(), &salt, LINK_NUMBER_INFO);
        let value = u32::from_be_bytes([digits[0], digits[1], digits[2], digits[3]]) % 1_000_000;
        Ok(LinkAgreement {
            key,
            number: format!("{:03} {:03}", value / 1000, value % 1000),
        })
    }
}

/// Whether `public` is what `commitment` promised.
pub fn keeps_commitment(public: &str, commitment: &str) -> bool {
    unb64_array::<32>(public).is_ok_and(|key| commitment_of(&key) == commitment)
}

fn commitment_of(public: &[u8; 32]) -> String {
    b64(&Sha256::digest(public))
}

impl LinkAgreement {
    pub fn seal(&self, link: Id, bundle: &KeyBundle) -> Result<String, E2eeError> {
        let aad = [LINK_AAD, &link.0.to_be_bytes()].concat();
        seal(&self.key, &aad, &bundle.to_bytes()?)
    }

    pub fn open(&self, link: Id, user: Id, sealed: &str) -> Result<KeyBundle, E2eeError> {
        let aad = [LINK_AAD, &link.0.to_be_bytes()].concat();
        KeyBundle::from_bytes(&open(&self.key, &aad, sealed)?, user)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(user: Id) -> KeyBundle {
        KeyBundle {
            user,
            identities: vec!["secret-one".into(), "secret-two".into()],
            channel_keys: vec![(Id(7), 1, "key".into())],
        }
    }

    #[test]
    fn a_recovery_key_reads_back_however_it_is_typed() {
        let key = RecoveryKey::generate();
        let text = key.to_text();
        assert_eq!(text.len(), RECOVERY_CHARS + 12);
        assert_eq!(text.split('-').count(), 13);
        let typed = text.to_lowercase().replace('-', " ").replace('0', "o");
        let back = RecoveryKey::parse(&typed).expect("reads back");
        assert_eq!(back.0.as_slice(), key.0.as_slice());
        // One letter short, or a wrong letter where only zero bits fit, is not a key.
        assert!(RecoveryKey::parse(&text[1..]).is_none());
        assert!(RecoveryKey::parse("not a key").is_none());
    }

    #[test]
    fn a_backup_opens_with_its_key_only_and_for_its_account_only() {
        let key = RecoveryKey::generate();
        let sealed = key.seal(&bundle(Id(1))).unwrap();
        let opened = key.open(Id(1), &sealed).unwrap();
        assert_eq!(opened.identities, ["secret-one", "secret-two"]);
        assert_eq!(opened.channel_keys, [(Id(7), 1, "key".to_owned())]);
        assert!(matches!(
            RecoveryKey::generate().open(Id(1), &sealed),
            Err(E2eeError::Tampered)
        ));
        assert!(key.open(Id(2), &sealed).is_err());
    }

    #[test]
    fn both_sides_of_a_link_see_the_same_number_and_share_the_bundle() {
        let link = Id(42);
        let (asking, answering) = (LinkSide::default(), LinkSide::default());
        let commitment = asking.commitment();
        let theirs = answering.agree(&asking.public(), false, link).unwrap();
        let mine = asking.agree(&answering.public(), true, link).unwrap();
        assert_eq!(mine.number, theirs.number);
        assert_eq!(mine.number.len(), 7);
        assert!(keeps_commitment(&asking.public(), &commitment));
        let sealed = theirs.seal(link, &bundle(Id(1))).unwrap();
        assert_eq!(mine.open(link, Id(1), &sealed).unwrap().identities.len(), 2);
    }

    #[test]
    fn someone_in_between_shows_other_numbers_and_breaks_the_commitment() {
        let link = Id(42);
        let (asking, answering, between) = (
            LinkSide::default(),
            LinkSide::default(),
            LinkSide::default(),
        );
        let commitment = asking.commitment();
        // The server hands each side its own key instead of the other's.
        let mine = asking.agree(&between.public(), true, link).unwrap();
        let theirs = answering.agree(&between.public(), false, link).unwrap();
        assert_ne!(mine.number, theirs.number);
        // And it can't swap the asking key afterwards without the commitment noticing.
        assert!(!keeps_commitment(&between.public(), &commitment));
        let sealed = theirs.seal(link, &bundle(Id(1))).unwrap();
        assert!(mine.open(link, Id(1), &sealed).is_err());
    }
}
