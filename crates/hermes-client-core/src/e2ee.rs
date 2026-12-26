//! End-to-end encryption (docs/e2ee.md): what the server must not be able to read is sealed here,
//! before it leaves this device, and opened here when it arrives.
//!
//! - Every device has an Ed25519 key (signs) and an X25519 key (is encrypted to), created by
//!   itself, kept in the OS credential store and never sent anywhere. The server only hands out
//!   the public parts, so the first key seen for someone is pinned ([`Directory`]) and a new device
//!   afterwards raises a notice.
//! - A message is encrypted with a random key, which is sealed separately for each device of each
//!   recipient with a one-time X25519 key (HKDF-SHA256 and ChaCha20-Poly1305), and the whole is
//!   signed by the sending device. No ratchet: messages live on the server and any of a person's
//!   devices must be able to read them later, so a stolen device key opens its past messages.
//! - Voice: every participant has a random sender key, sent to the others sealed the same way and
//!   replaced whenever someone joins or leaves. Voice, stream sound and stream video each use a key
//!   derived from it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, XChaCha20Poly1305};
use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use hermes_proto::e2ee::{
    DeviceKeys, Envelope, EpochCheck, LETTERBOX_VERSION, Letterbox, RegisterDeviceRequest,
    SealedChannelKey, SignedLetterbox, VERSION, VoiceKey, Vouch, WrappedKey,
};
use hermes_proto::id::Id;
use hermes_proto::voice::{AudioHeader, AudioKind, HEADER_LEN, MAX_DATAGRAM, VIDEO_HEADER_LEN};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;
pub use zeroize::Zeroizing;

use crate::disk::{WriteOptions, write_atomic_with};
use crate::sync::LockAny;

const WRAP_INFO: &[u8] = b"hermes-e2ee/v1/wrap";
const MESSAGE_SIG: &[u8] = b"hermes-e2ee/v1/message";
const MESSAGE_AAD: &[u8] = b"hermes-e2ee/v1/message-aad";
const VOICE_SIG: &[u8] = b"hermes-e2ee/v1/voice-key";
const DEVICE_SIG: &[u8] = b"hermes-e2ee/v1/device";
const VOUCH_SIG: &[u8] = b"hermes-e2ee/v1/vouch";
const SAFETY: &[u8] = b"hermes-e2ee/v1/safety-number";
const FILE_AAD: &[u8] = b"hermes-e2ee/v1/file";
const FILE_CHUNK_AAD: &[u8] = b"hermes-e2ee/v1/file-chunk";

/// How much of a file each sealed piece holds (see [`seal_file_chunked`]).
pub const FILE_CHUNK: u32 = 64 * 1024;
/// What sealing adds to each piece: its tag.
pub const CHUNK_TAG: u64 = 16;
const CHANNEL_MESSAGE_SIG: &[u8] = b"hermes-e2ee/v1/channel-message";
const CHANNEL_WRAP_AAD: &[u8] = b"hermes-e2ee/v1/channel-wrap";
const CHANNEL_KEY_SIG: &[u8] = b"hermes-e2ee/v1/channel-key";
/// The proof of [`handover_proof`], the hash of [`epoch_check`] and its signature.
const HANDOVER_PROOF: &[u8] = b"hermes-e2ee/v1/handover-proof";
const EPOCH_HASH: &[u8] = b"hermes-e2ee/v1/epoch-hash";
const EPOCH_CHECK_SIG: &[u8] = b"hermes-e2ee/v1/epoch-check";
const REACTION_INFO: &[u8] = b"hermes-e2ee/v1/reaction";
/// A channel's letterbox: its secret, wrapping a message's key for it, and signing such a message.
const LETTERBOX_SECRET: &[u8] = b"hermes-e2ee/v1/letterbox";
const LETTERBOX_WRAP: &[u8] = b"hermes-e2ee/v1/letterbox-wrap";
const LETTERBOX_MESSAGE_SIG: &[u8] = b"hermes-e2ee/v1/letterbox-message";
const LETTERBOX_SIG: &[u8] = b"hermes-e2ee/v1/letterbox-key";
/// What people and bots send each other outside of messages.
const BOT_CALL_SIG: &[u8] = b"hermes-e2ee/v1/bot-call";
const BOT_REPLY_SIG: &[u8] = b"hermes-e2ee/v1/bot-reply";
/// The owner's word for a bot's keys.
const BOT_VOUCH_SIG: &[u8] = b"hermes-e2ee/v1/bot-vouch";
const LOCAL_AAD: &[u8] = b"hermes-e2ee/v1/local";
/// A sealed reaction starts with this, so it cannot be mistaken for an emoji.
pub const REACTION_PREFIX: &str = hermes_proto::e2ee::SEALED_REACTION_PREFIX;
/// Reactions are padded to this many bytes: which emoji it is should not show in its length.
const REACTION_PADDING: usize = 48;
/// Message plaintext is padded to a multiple of this, so its length says little.
const MESSAGE_PADDING: usize = 256;
/// Voice plaintext is padded to a multiple of this: the size of an Opus frame follows what is said.
const VOICE_PADDING: usize = 32;
/// Which of a participant's old keys are kept, for packets still on their way.
const KEPT_GENERATIONS: u8 = 3;
/// The generation and packet counter in front of sealed voice.
const SEAL_PREFIX: usize = 7;
const TAG_LEN: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum E2eeError {
    Malformed,
    /// Sealed, but not for this device.
    NotForThisDevice,
    /// The signature or the data does not hold up.
    Tampered,
    /// Nobody to send to: the named person has no device yet.
    NoDevices(Id),
}

impl std::fmt::Display for E2eeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            E2eeError::Malformed => f.write_str("malformed encrypted data"),
            E2eeError::NotForThisDevice => f.write_str("not encrypted for this device"),
            E2eeError::Tampered => f.write_str("the encrypted data was changed"),
            E2eeError::NoDevices(_) => f.write_str("this person has no encryption keys yet"),
        }
    }
}

pub(crate) fn b64(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub(crate) fn unb64(text: &str) -> Result<Vec<u8>, E2eeError> {
    B64.decode(text).map_err(|_| E2eeError::Malformed)
}

pub(crate) fn unb64_array<const N: usize>(text: &str) -> Result<[u8; N], E2eeError> {
    unb64(text)?.try_into().map_err(|_| E2eeError::Malformed)
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    rand::fill(&mut bytes);
    bytes
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A device's ID: a hash of its signing key, so an ID cannot be claimed for another key.
pub fn device_id(sign_key: &[u8; 32]) -> String {
    hex(&Sha256::digest(sign_key)[..16])
}

/// Length-prefixed fields, so that no two different lists of fields sign alike.
fn transcript(domain: &[u8], fields: &[&[u8]]) -> Vec<u8> {
    let mut hash = Sha256::new();
    for field in std::iter::once(domain).chain(fields.iter().copied()) {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    hash.finalize().to_vec()
}

/// This device's secret keys.
pub struct Identity {
    sign: SigningKey,
    dh: StaticSecret,
    device_id: String,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl Identity {
    pub fn generate() -> Identity {
        Identity::from_seeds(random(), random())
    }

    fn from_seeds(mut sign: [u8; 32], mut dh: [u8; 32]) -> Identity {
        let signing = SigningKey::from_bytes(&sign);
        let secret = StaticSecret::from(dh);
        sign.zeroize();
        dh.zeroize();
        let device_id = device_id(signing.verifying_key().as_bytes());
        Identity {
            sign: signing,
            dh: secret,
            device_id,
        }
    }

    /// What is kept in the credential store.
    pub fn to_secret(&self) -> Zeroizing<String> {
        let mut seeds = Zeroizing::new([0u8; 64]);
        seeds[..32].copy_from_slice(&self.sign.to_bytes());
        seeds[32..].copy_from_slice(&self.dh.to_bytes());
        Zeroizing::new(b64(&*seeds))
    }

    pub fn from_secret(secret: &str) -> Option<Identity> {
        let bytes = Zeroizing::new(B64.decode(secret).ok()?);
        if bytes.len() != 64 {
            return None;
        }
        let mut sign = [0u8; 32];
        let mut dh = [0u8; 32];
        sign.copy_from_slice(&bytes[..32]);
        dh.copy_from_slice(&bytes[32..]);
        Some(Identity::from_seeds(sign, dh))
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// My public keys, signed for my account.
    pub fn public(&self, user: Id) -> DeviceKeys {
        let sign_key = self.sign.verifying_key().to_bytes();
        let dh_key = PublicKey::from(&self.dh).to_bytes();
        let signature = self
            .sign
            .sign(&transcript(DEVICE_SIG, &[&user.0.to_be_bytes(), &dh_key]));
        DeviceKeys {
            device_id: self.device_id.clone(),
            sign_key: b64(&sign_key),
            dh_key: b64(&dh_key),
            signature: b64(&signature.to_bytes()),
            revoked: false,
            vouch: None,
        }
    }

    /// Says that `device` is `user`'s too.
    pub fn vouch(&self, user: Id, device: &str) -> Vouch {
        let signed = transcript(VOUCH_SIG, &[&user.0.to_be_bytes(), device.as_bytes()]);
        Vouch {
            by: self.device_id.clone(),
            signature: b64(&self.sign.sign(&signed).to_bytes()),
        }
    }

    pub fn registration(&self, user: Id) -> RegisterDeviceRequest {
        let keys = self.public(user);
        RegisterDeviceRequest {
            device_id: keys.device_id,
            sign_key: keys.sign_key,
            dh_key: keys.dh_key,
            signature: keys.signature,
            account: false,
            vouch: None,
        }
    }

    /// Opens what was sealed for this device with [`wrap_for`].
    fn unwrap(
        &self,
        eph: &[u8; 32],
        keys: &[WrappedKey],
    ) -> Result<Zeroizing<[u8; 32]>, E2eeError> {
        let wrapped = keys
            .iter()
            .find(|k| k.device == self.device_id)
            .ok_or(E2eeError::NotForThisDevice)?;
        let wrapped = unb64(&wrapped.key)?;
        let my_public = PublicKey::from(&self.dh);
        let shared = self.dh.diffie_hellman(&PublicKey::from(*eph));
        if !shared.was_contributory() {
            return Err(E2eeError::Tampered);
        }
        let wrap_key = wrap_key(shared.as_bytes(), eph, my_public.as_bytes());
        let opened = wrap_cipher(&wrap_key)
            .decrypt(
                &[0u8; 12].into(),
                Payload {
                    msg: &wrapped,
                    aad: self.device_id.as_bytes(),
                },
            )
            .map_err(|_| E2eeError::Tampered)?;
        let opened = Zeroizing::new(opened);
        let key = <[u8; 32]>::try_from(opened.as_slice()).map_err(|_| E2eeError::Tampered)?;
        Ok(Zeroizing::new(key))
    }
}

fn wrap_key(shared: &[u8; 32], eph: &[u8; 32], recipient: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(eph);
    salt[32..].copy_from_slice(recipient);
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(&salt), shared)
        .expand(WRAP_INFO, key.as_mut())
        .expect("32 bytes is a valid length");
    key
}

fn wrap_cipher(key: &[u8; 32]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(&(*key).into())
}

/// Seals `key` for each device with one one-time key. Each device's wrapping key is unique to that
/// one-time key, so the fixed nonce is never used twice with a key.
fn wrap_for(
    key: &[u8; 32],
    devices: &[DeviceKeys],
) -> Result<([u8; 32], Vec<WrappedKey>), E2eeError> {
    // Fresh for every call and dropped (and wiped) at its end: one-time, whatever its type's name.
    let eph_secret = StaticSecret::from(random::<32>());
    let eph = PublicKey::from(&eph_secret).to_bytes();
    let mut wrapped = Vec::with_capacity(devices.len());
    for device in devices {
        let recipient: [u8; 32] = unb64_array(&device.dh_key)?;
        let shared = eph_secret.diffie_hellman(&PublicKey::from(recipient));
        if !shared.was_contributory() {
            return Err(E2eeError::Malformed);
        }
        let wrap = wrap_key(shared.as_bytes(), &eph, &recipient);
        let sealed = wrap_cipher(&wrap)
            .encrypt(
                &[0u8; 12].into(),
                Payload {
                    msg: key.as_slice(),
                    aad: device.device_id.as_bytes(),
                },
            )
            .map_err(|_| E2eeError::Malformed)?;
        wrapped.push(WrappedKey {
            device: device.device_id.clone(),
            key: b64(&sealed),
        });
    }
    Ok((eph, wrapped))
}

/// An attachment as its message describes it: the real name and the key are only in here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InnerAttachment {
    pub id: Id,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waveform: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub key: String,
    pub nonce: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<hermes_proto::e2ee::Compression>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<hermes_proto::e2ee::SealedThumb>,
    /// Sealed in pieces of this size ([`seal_file_chunked`]); `None`: one block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_size: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spoiler: bool,
    /// What it shows, in the sender's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

/// What a message says, inside its envelope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inner {
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<InnerAttachment>,
    /// The message this answers, and a line of it: the server cannot make that line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_excerpt: Option<String>,
    /// When it was written, so that the server cannot post an old message as a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<i64>,
    /// The message this text replaces, when it is an edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<Id>,
    /// What can be voted on, when it is a poll; the text is the question.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub poll_options: Vec<String>,
    /// What can be pressed under it, when a bot wrote it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<hermes_proto::bots::Control>,
}

/// How far a message's own clock may be from the server's before it counts as replayed.
const REPLAY_WINDOW_MS: i64 = 60 * 60 * 1000;

/// Whether what a message says of itself contradicts where the server put it. Messages from
/// before these fields existed have neither and pass.
pub fn replayed(inner: &Inner, message: Id, edited_at: Option<i64>) -> bool {
    if let Some(edits) = inner.edits
        && (edits != message || edited_at.is_none())
    {
        return true;
    }
    let Some(sent_at) = inner.sent_at else {
        return false;
    };
    // An edited message showing its original text.
    if edited_at.is_some() && inner.edits.is_none() {
        return true;
    }
    let stamped = edited_at.unwrap_or(message.timestamp_ms() as i64);
    (stamped - sent_at).abs() > REPLAY_WINDOW_MS
}

fn message_transcript(
    channel: Id,
    author: Id,
    device: &str,
    eph: &str,
    nonce: &str,
    ciphertext: &str,
    keys: &[WrappedKey],
) -> Vec<u8> {
    let mut list = Vec::new();
    for key in keys {
        list.extend_from_slice(key.device.as_bytes());
        list.push(0);
        list.extend_from_slice(key.key.as_bytes());
        list.push(0);
    }
    transcript(
        MESSAGE_SIG,
        &[
            &[VERSION],
            &channel.0.to_be_bytes(),
            &author.0.to_be_bytes(),
            device.as_bytes(),
            eph.as_bytes(),
            nonce.as_bytes(),
            ciphertext.as_bytes(),
            &list,
        ],
    )
}

fn message_aad(channel: Id, author: Id, device: &str) -> Vec<u8> {
    transcript(
        MESSAGE_AAD,
        &[
            &channel.0.to_be_bytes(),
            &author.0.to_be_bytes(),
            device.as_bytes(),
        ],
    )
}

/// Encrypts a message for `devices` and signs it. `devices` must include my own, or I cannot read
/// it back.
/// A message as bytes to encrypt: its length, its JSON, and padding.
fn padded(inner: &impl Serialize) -> Result<Zeroizing<Vec<u8>>, E2eeError> {
    let json = Zeroizing::new(serde_json::to_vec(inner).map_err(|_| E2eeError::Malformed)?);
    let mut plain = Zeroizing::new(Vec::with_capacity(json.len() + 4 + MESSAGE_PADDING));
    plain.extend_from_slice(&(json.len() as u32).to_be_bytes());
    plain.extend_from_slice(&json);
    let padded = plain.len().next_multiple_of(MESSAGE_PADDING);
    plain.resize(padded, 0);
    Ok(plain)
}

/// Undoes [`padded`].
fn unpadded<T: serde::de::DeserializeOwned>(plain: &[u8]) -> Result<T, E2eeError> {
    if plain.len() < 4 {
        return Err(E2eeError::Malformed);
    }
    let len = u32::from_be_bytes([plain[0], plain[1], plain[2], plain[3]]) as usize;
    // `4 + len` could overflow where `usize` is 32 bits.
    let json = plain[4..].get(..len).ok_or(E2eeError::Malformed)?;
    serde_json::from_slice(json).map_err(|_| E2eeError::Malformed)
}

pub fn seal_message(
    identity: &Identity,
    author: Id,
    channel: Id,
    devices: &[DeviceKeys],
    inner: &Inner,
) -> Result<Envelope, E2eeError> {
    let plain = padded(inner)?;

    let key = Zeroizing::new(random::<32>());
    let nonce: [u8; 24] = random();
    let aad = message_aad(channel, author, &identity.device_id);
    let ciphertext = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: &plain,
                aad: &aad,
            },
        )
        .map_err(|_| E2eeError::Malformed)?;
    let (eph, keys) = wrap_for(&key, devices)?;
    let (eph, nonce, ciphertext) = (b64(&eph), b64(&nonce), b64(&ciphertext));
    let signature = identity.sign.sign(&message_transcript(
        channel,
        author,
        &identity.device_id,
        &eph,
        &nonce,
        &ciphertext,
        &keys,
    ));
    Ok(Envelope {
        v: VERSION,
        device: identity.device_id.clone(),
        eph,
        nonce,
        ciphertext,
        keys,
        sig: b64(&signature.to_bytes()),
        epoch: None,
    })
}

fn verify(device: &DeviceKeys, message: &[u8], signature: &str) -> Result<(), E2eeError> {
    let key: [u8; 32] = unb64_array(&device.sign_key)?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| E2eeError::Malformed)?;
    let signature: [u8; 64] = unb64_array(signature)?;
    key.verify(message, &Signature::from_bytes(&signature))
        .map_err(|_| E2eeError::Tampered)
}

/// Checks and decrypts a message. `sender` is the pinned device `envelope.device` names.
pub fn open_message(
    identity: &Identity,
    author: Id,
    channel: Id,
    sender: &DeviceKeys,
    envelope: &Envelope,
) -> Result<Inner, E2eeError> {
    open_message_keyed(identity, author, channel, sender, envelope).map(|(inner, _)| inner)
}

/// [`open_message`], and the message's key, encoded: reactions are sealed with it.
pub fn open_message_keyed(
    identity: &Identity,
    author: Id,
    channel: Id,
    sender: &DeviceKeys,
    envelope: &Envelope,
) -> Result<(Inner, Zeroizing<String>), E2eeError> {
    if envelope.v != VERSION || envelope.device != sender.device_id || envelope.epoch.is_some() {
        return Err(E2eeError::Malformed);
    }
    let digest = message_transcript(
        channel,
        author,
        &envelope.device,
        &envelope.eph,
        &envelope.nonce,
        &envelope.ciphertext,
        &envelope.keys,
    );
    verify(sender, &digest, &envelope.sig)?;
    let eph: [u8; 32] = unb64_array(&envelope.eph)?;
    let key = identity.unwrap(&eph, &envelope.keys)?;
    let nonce: [u8; 24] = unb64_array(&envelope.nonce)?;
    let ciphertext = unb64(&envelope.ciphertext)?;
    let aad = message_aad(channel, author, &envelope.device);
    let plain = Zeroizing::new(
        XChaCha20Poly1305::new(&(*key).into())
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| E2eeError::Tampered)?,
    );
    Ok((unpadded(&plain)?, encode_key(&key)))
}

fn channel_digest(envelope_digest: &[u8], epoch: u32) -> Vec<u8> {
    transcript(
        CHANNEL_MESSAGE_SIG,
        &[envelope_digest, &epoch.to_be_bytes()],
    )
}

fn channel_wrap_aad(channel: Id, epoch: u32) -> Vec<u8> {
    transcript(
        CHANNEL_WRAP_AAD,
        &[&channel.0.to_be_bytes(), &epoch.to_be_bytes()],
    )
}

/// A new key for a channel.
pub fn new_channel_key() -> Zeroizing<[u8; 32]> {
    Zeroizing::new(random::<32>())
}

pub fn encode_key(key: &[u8; 32]) -> Zeroizing<String> {
    Zeroizing::new(b64(key))
}

pub fn decode_key(text: &str) -> Result<Zeroizing<[u8; 32]>, E2eeError> {
    unb64_array::<32>(text).map(Zeroizing::new)
}

/// Seals a message for a server channel: under a random key of its own, which is itself sealed
/// under the channel's current key.
pub fn seal_channel_message(
    identity: &Identity,
    author: Id,
    channel: Id,
    epoch: u32,
    epoch_key: &[u8; 32],
    inner: &Inner,
) -> Result<Envelope, E2eeError> {
    let plain = padded(inner)?;
    let key = Zeroizing::new(random::<32>());
    let nonce: [u8; 24] = random();
    let aad = message_aad(channel, author, &identity.device_id);
    let ciphertext = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: &plain,
                aad: &aad,
            },
        )
        .map_err(|_| E2eeError::Malformed)?;
    let wrap_nonce: [u8; 24] = random();
    let wrapped = XChaCha20Poly1305::new(&(*epoch_key).into())
        .encrypt(
            &wrap_nonce.into(),
            Payload {
                msg: key.as_slice(),
                aad: &channel_wrap_aad(channel, epoch),
            },
        )
        .map_err(|_| E2eeError::Malformed)?;
    let keys = vec![WrappedKey {
        device: String::new(),
        key: b64(&[wrap_nonce.as_slice(), &wrapped].concat()),
    }];
    let (nonce, ciphertext) = (b64(&nonce), b64(&ciphertext));
    let digest = message_transcript(
        channel,
        author,
        &identity.device_id,
        "",
        &nonce,
        &ciphertext,
        &keys,
    );
    let signature = identity.sign.sign(&channel_digest(&digest, epoch));
    Ok(Envelope {
        v: VERSION,
        device: identity.device_id.clone(),
        eph: String::new(),
        nonce,
        ciphertext,
        keys,
        sig: b64(&signature.to_bytes()),
        epoch: Some(epoch),
    })
}

/// Checks and decrypts a message of a server channel, with the key of its epoch. Also gives the
/// message's own key, encoded: reactions are sealed with it.
pub fn open_channel_message(
    author: Id,
    channel: Id,
    sender: &DeviceKeys,
    envelope: &Envelope,
    epoch_key: &[u8; 32],
) -> Result<(Inner, Zeroizing<String>), E2eeError> {
    let epoch = envelope.epoch.ok_or(E2eeError::Malformed)?;
    if envelope.device != sender.device_id {
        return Err(E2eeError::Malformed);
    }
    let by_letterbox = match envelope.v {
        VERSION => false,
        LETTERBOX_VERSION => true,
        _ => return Err(E2eeError::Malformed),
    };
    let digest = message_transcript(
        channel,
        author,
        &envelope.device,
        &envelope.eph,
        &envelope.nonce,
        &envelope.ciphertext,
        &envelope.keys,
    );
    let signed = if by_letterbox {
        letterbox_digest(&digest, epoch)
    } else {
        channel_digest(&digest, epoch)
    };
    verify(sender, &signed, &envelope.sig)?;
    let [wrapped] = envelope.keys.as_slice() else {
        return Err(E2eeError::Malformed);
    };
    let key = if by_letterbox {
        let eph: [u8; 32] = unb64_array(&envelope.eph)?;
        open_letter(epoch_key, channel, epoch, &eph, &unb64(&wrapped.key)?)?
    } else {
        open_channel_wrap(epoch_key, channel, epoch, &unb64(&wrapped.key)?)?
    };
    let nonce: [u8; 24] = unb64_array(&envelope.nonce)?;
    let ciphertext = unb64(&envelope.ciphertext)?;
    let aad = message_aad(channel, author, &envelope.device);
    let plain = Zeroizing::new(
        XChaCha20Poly1305::new(&(*key).into())
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| E2eeError::Tampered)?,
    );
    Ok((unpadded(&plain)?, encode_key(&key)))
}

/// The message key a member sealed under the channel's key.
fn open_channel_wrap(
    epoch_key: &[u8; 32],
    channel: Id,
    epoch: u32,
    wrapped: &[u8],
) -> Result<Zeroizing<[u8; 32]>, E2eeError> {
    if wrapped.len() < 24 {
        return Err(E2eeError::Malformed);
    }
    let (wrap_nonce, wrapped) = wrapped.split_at(24);
    let wrap_nonce: [u8; 24] = wrap_nonce.try_into().map_err(|_| E2eeError::Malformed)?;
    let opened = Zeroizing::new(
        XChaCha20Poly1305::new(&(*epoch_key).into())
            .decrypt(
                &wrap_nonce.into(),
                Payload {
                    msg: wrapped,
                    aad: &channel_wrap_aad(channel, epoch),
                },
            )
            .map_err(|_| E2eeError::Tampered)?,
    );
    let key: [u8; 32] = opened
        .as_slice()
        .try_into()
        .map_err(|_| E2eeError::Tampered)?;
    Ok(Zeroizing::new(key))
}

// ---- letterboxes and bots --------------------------------------------------------------------

/// The key pair of a channel's letterbox. Whoever holds the channel's key can make it; its public
/// half lets a bot put messages in without being able to read any.
fn letterbox_secret(epoch_key: &[u8; 32], channel: Id, epoch: u32) -> StaticSecret {
    let mut secret = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, epoch_key)
        .expand(
            &transcript(
                LETTERBOX_SECRET,
                &[&channel.0.to_be_bytes(), &epoch.to_be_bytes()],
            ),
            secret.as_mut(),
        )
        .expect("32 bytes is a valid length");
    StaticSecret::from(*secret)
}

/// The public half of a channel's letterbox.
pub fn letterbox(epoch_key: &[u8; 32], channel: Id, epoch: u32) -> Letterbox {
    let public = PublicKey::from(&letterbox_secret(epoch_key, channel, epoch));
    Letterbox {
        epoch,
        key: b64(public.as_bytes()),
    }
}

fn letterbox_transcript(channel: Id, user: Id, device: &str, letterbox: &Letterbox) -> Vec<u8> {
    transcript(
        LETTERBOX_SIG,
        &[
            &channel.0.to_be_bytes(),
            &user.0.to_be_bytes(),
            device.as_bytes(),
            &letterbox.epoch.to_be_bytes(),
            letterbox.key.as_bytes(),
        ],
    )
}

/// The letterbox with a member's word for it, for the server to pass on to bots.
pub fn sign_letterbox(
    identity: &Identity,
    me: Id,
    channel: Id,
    epoch: u32,
    epoch_key: &[u8; 32],
) -> SignedLetterbox {
    let letterbox = letterbox(epoch_key, channel, epoch);
    let signed = letterbox_transcript(channel, me, &identity.device_id, &letterbox);
    SignedLetterbox {
        letterbox,
        user_id: me,
        device: identity.device_id.clone(),
        sig: b64(&identity.sign.sign(&signed).to_bytes()),
    }
}

/// Whether `signer` stands for this letterbox.
pub fn letterbox_is_signed(channel: Id, signed: &SignedLetterbox, signer: &DeviceKeys) -> bool {
    let said = letterbox_transcript(channel, signed.user_id, &signed.device, &signed.letterbox);
    signed.device == signer.device_id && verify(signer, &said, &signed.sig).is_ok()
}

fn letterbox_digest(envelope_digest: &[u8], epoch: u32) -> Vec<u8> {
    transcript(
        LETTERBOX_MESSAGE_SIG,
        &[envelope_digest, &epoch.to_be_bytes()],
    )
}

fn letter_aad(channel: Id, epoch: u32) -> Vec<u8> {
    transcript(
        LETTERBOX_WRAP,
        &[&channel.0.to_be_bytes(), &epoch.to_be_bytes()],
    )
}

fn open_letter(
    epoch_key: &[u8; 32],
    channel: Id,
    epoch: u32,
    eph: &[u8; 32],
    wrapped: &[u8],
) -> Result<Zeroizing<[u8; 32]>, E2eeError> {
    let secret = letterbox_secret(epoch_key, channel, epoch);
    let shared = secret.diffie_hellman(&PublicKey::from(*eph));
    if !shared.was_contributory() {
        return Err(E2eeError::Tampered);
    }
    let wrap = wrap_key(shared.as_bytes(), eph, PublicKey::from(&secret).as_bytes());
    let opened = wrap_cipher(&wrap)
        .decrypt(
            &[0u8; 12].into(),
            Payload {
                msg: wrapped,
                aad: &letter_aad(channel, epoch),
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| E2eeError::Tampered)?;
    <[u8; 32]>::try_from(opened.as_slice())
        .map(Zeroizing::new)
        .map_err(|_| E2eeError::Tampered)
}

/// Seals a message for a server channel whose key the author does not have, only its letterbox.
/// Everyone who holds the channel's key opens it like any other ([`open_channel_message`]).
pub fn seal_letter(
    identity: &Identity,
    author: Id,
    channel: Id,
    letterbox: &Letterbox,
    inner: &Inner,
) -> Result<Envelope, E2eeError> {
    let plain = padded(inner)?;
    let key = Zeroizing::new(random::<32>());
    let nonce: [u8; 24] = random();
    let ciphertext = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: &plain,
                aad: &message_aad(channel, author, &identity.device_id),
            },
        )
        .map_err(|_| E2eeError::Malformed)?;
    let recipient: [u8; 32] = unb64_array(&letterbox.key)?;
    // One-time, as in `wrap_for`.
    let eph_secret = StaticSecret::from(random::<32>());
    let eph = PublicKey::from(&eph_secret).to_bytes();
    let shared = eph_secret.diffie_hellman(&PublicKey::from(recipient));
    if !shared.was_contributory() {
        return Err(E2eeError::Malformed);
    }
    let wrapped = wrap_cipher(&wrap_key(shared.as_bytes(), &eph, &recipient))
        .encrypt(
            &[0u8; 12].into(),
            Payload {
                msg: key.as_slice(),
                aad: &letter_aad(channel, letterbox.epoch),
            },
        )
        .map_err(|_| E2eeError::Malformed)?;
    let keys = vec![WrappedKey {
        device: String::new(),
        key: b64(&wrapped),
    }];
    let (eph, nonce, ciphertext) = (b64(&eph), b64(&nonce), b64(&ciphertext));
    let device = &identity.device_id;
    let digest = message_transcript(channel, author, device, &eph, &nonce, &ciphertext, &keys);
    let signature = identity
        .sign
        .sign(&letterbox_digest(&digest, letterbox.epoch));
    Ok(Envelope {
        v: LETTERBOX_VERSION,
        device: device.clone(),
        eph,
        nonce,
        ciphertext,
        keys,
        sig: b64(&signature.to_bytes()),
        epoch: Some(letterbox.epoch),
    })
}

/// Which way something between a person and a bot goes. Each signs differently, so the server
/// cannot turn one into the other, or into a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotMail {
    /// From a person to the bot.
    Call,
    /// From the bot to one person.
    Reply,
}

impl BotMail {
    fn digest(self, envelope_digest: &[u8], to: Id) -> Vec<u8> {
        let domain = match self {
            BotMail::Call => BOT_CALL_SIG,
            BotMail::Reply => BOT_REPLY_SIG,
        };
        transcript(domain, &[envelope_digest, &to.0.to_be_bytes()])
    }
}

/// Seals `body` from `from` to `to`'s devices, about `channel`.
pub fn seal_bot_mail(
    identity: &Identity,
    mail: BotMail,
    from: Id,
    to: Id,
    channel: Id,
    devices: &[DeviceKeys],
    body: &impl Serialize,
) -> Result<Envelope, E2eeError> {
    if devices.is_empty() {
        return Err(E2eeError::NoDevices(to));
    }
    let plain = padded(body)?;
    let key = Zeroizing::new(random::<32>());
    let nonce: [u8; 24] = random();
    let device = &identity.device_id;
    let ciphertext = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: &plain,
                aad: &message_aad(channel, from, device),
            },
        )
        .map_err(|_| E2eeError::Malformed)?;
    let (eph, keys) = wrap_for(&key, devices)?;
    let (eph, nonce, ciphertext) = (b64(&eph), b64(&nonce), b64(&ciphertext));
    let digest = message_transcript(channel, from, device, &eph, &nonce, &ciphertext, &keys);
    let signature = identity.sign.sign(&mail.digest(&digest, to));
    Ok(Envelope {
        v: VERSION,
        device: device.clone(),
        eph,
        nonce,
        ciphertext,
        keys,
        sig: b64(&signature.to_bytes()),
        epoch: None,
    })
}

/// Checks and opens what [`seal_bot_mail`] sealed. `sender` is the pinned device it names.
pub fn open_bot_mail<T: serde::de::DeserializeOwned>(
    identity: &Identity,
    mail: BotMail,
    from: Id,
    to: Id,
    channel: Id,
    sender: &DeviceKeys,
    envelope: &Envelope,
) -> Result<T, E2eeError> {
    if envelope.v != VERSION || envelope.device != sender.device_id || envelope.epoch.is_some() {
        return Err(E2eeError::Malformed);
    }
    let digest = message_transcript(
        channel,
        from,
        &envelope.device,
        &envelope.eph,
        &envelope.nonce,
        &envelope.ciphertext,
        &envelope.keys,
    );
    verify(sender, &mail.digest(&digest, to), &envelope.sig)?;
    let eph: [u8; 32] = unb64_array(&envelope.eph)?;
    let key = identity.unwrap(&eph, &envelope.keys)?;
    let nonce: [u8; 24] = unb64_array(&envelope.nonce)?;
    let plain = XChaCha20Poly1305::new(&(*key).into())
        .decrypt(
            &nonce.into(),
            Payload {
                msg: &unb64(&envelope.ciphertext)?,
                aad: &message_aad(channel, from, &envelope.device),
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| E2eeError::Tampered)?;
    unpadded(&plain)
}

fn bot_vouch_transcript(owner: Id, bot: Id, device: &str) -> Vec<u8> {
    transcript(
        BOT_VOUCH_SIG,
        &[
            &owner.0.to_be_bytes(),
            &bot.0.to_be_bytes(),
            device.as_bytes(),
        ],
    )
}

impl Identity {
    /// The word of a bot's owner that these are the bot's keys.
    pub fn vouch_for_bot(&self, owner: Id, bot: Id, device: &str) -> Vouch {
        let signed = bot_vouch_transcript(owner, bot, device);
        Vouch {
            by: self.device_id.clone(),
            signature: b64(&self.sign.sign(&signed).to_bytes()),
        }
    }
}

/// Whether `owner_device` stands for this device of the bot.
pub fn bot_is_vouched(owner: Id, bot: Id, device: &DeviceKeys, owner_device: &DeviceKeys) -> bool {
    device.vouch.as_ref().is_some_and(|vouch| {
        let signed = bot_vouch_transcript(owner, bot, &device.device_id);
        vouch.by == owner_device.device_id
            && verify(owner_device, &signed, &vouch.signature).is_ok()
    })
}

fn channel_key_transcript(channel: Id, sealed: &SealedChannelKey) -> Vec<u8> {
    transcript(
        CHANNEL_KEY_SIG,
        &[
            &channel.0.to_be_bytes(),
            &sealed.epoch.to_be_bytes(),
            &sealed.user_id.0.to_be_bytes(),
            sealed.device.as_bytes(),
            &sealed.sender_id.0.to_be_bytes(),
            sealed.sender_device.as_bytes(),
            sealed.eph.as_bytes(),
            sealed.key.as_bytes(),
        ],
    )
}

/// Seals a channel's key of one epoch for one device, and signs that.
pub fn seal_channel_key(
    identity: &Identity,
    me: Id,
    channel: Id,
    epoch: u32,
    key: &[u8; 32],
    user: Id,
    device: &DeviceKeys,
) -> Result<SealedChannelKey, E2eeError> {
    let (eph, wrapped) = wrap_for(key, std::slice::from_ref(device))?;
    let wrapped = wrapped.into_iter().next().ok_or(E2eeError::Malformed)?;
    let mut sealed = SealedChannelKey {
        epoch,
        user_id: user,
        device: device.device_id.clone(),
        sender_id: me,
        sender_device: identity.device_id.clone(),
        eph: b64(&eph),
        key: wrapped.key,
        sig: String::new(),
        proof: Some(handover_proof(key, channel, epoch, user, &device.device_id)),
    };
    let signature = identity
        .sign
        .sign(&channel_key_transcript(channel, &sealed));
    sealed.sig = b64(&signature.to_bytes());
    Ok(sealed)
}

/// Made with the channel key over the device it is handed to. A server that makes up a device can
/// sign for it, but cannot make this: it does not have the key.
fn handover_proof(key: &[u8; 32], channel: Id, epoch: u32, user: Id, device: &str) -> String {
    keyed_hash(
        key,
        HANDOVER_PROOF,
        &[
            &channel.0.to_be_bytes(),
            &epoch.to_be_bytes(),
            &user.0.to_be_bytes(),
            device.as_bytes(),
        ],
    )
}

fn keyed_hash(key: &[u8; 32], domain: &[u8], fields: &[&[u8]]) -> String {
    let mut out = [0u8; 32];
    Hkdf::<Sha256>::new(None, key)
        .expand(&transcript(domain, fields), &mut out)
        .expect("32 bytes is a valid length");
    b64(&out)
}

/// Whether someone who holds `key` let the device of `sealed` in.
pub fn proves_handover(key: &[u8; 32], channel: Id, sealed: &SealedChannelKey) -> bool {
    sealed.proof.as_ref().is_some_and(|proof| {
        *proof == handover_proof(key, channel, sealed.epoch, sealed.user_id, &sealed.device)
    })
}

fn epoch_hash(key: &[u8; 32], channel: Id, epoch: u32) -> String {
    keyed_hash(
        key,
        EPOCH_HASH,
        &[&channel.0.to_be_bytes(), &epoch.to_be_bytes()],
    )
}

fn epoch_check_transcript(channel: Id, check: &EpochCheck) -> Vec<u8> {
    transcript(
        EPOCH_CHECK_SIG,
        &[
            &channel.0.to_be_bytes(),
            &check.epoch.to_be_bytes(),
            &check.user_id.0.to_be_bytes(),
            check.device.as_bytes(),
            check.hash.as_bytes(),
        ],
    )
}

/// What the key I just made for a channel is, for devices handed it later to check.
pub fn epoch_check(
    identity: &Identity,
    me: Id,
    channel: Id,
    epoch: u32,
    key: &[u8; 32],
) -> EpochCheck {
    let mut check = EpochCheck {
        epoch,
        user_id: me,
        device: identity.device_id.clone(),
        hash: epoch_hash(key, channel, epoch),
        sig: String::new(),
    };
    let signature = identity.sign.sign(&epoch_check_transcript(channel, &check));
    check.sig = b64(&signature.to_bytes());
    check
}

/// Whether `key` is not what the maker of its epoch said it is. A check that `maker` did not sign
/// says nothing.
pub fn contradicts_check(
    key: &[u8; 32],
    channel: Id,
    check: &EpochCheck,
    maker: &DeviceKeys,
) -> bool {
    check.device == maker.device_id
        && verify(maker, &epoch_check_transcript(channel, check), &check.sig).is_ok()
        && check.hash != epoch_hash(key, channel, check.epoch)
}

/// Checks and opens a channel's key handed to this device. `sender` is its pinned device.
pub fn open_channel_key(
    identity: &Identity,
    channel: Id,
    sealed: &SealedChannelKey,
    sender: &DeviceKeys,
) -> Result<Zeroizing<[u8; 32]>, E2eeError> {
    if sealed.sender_device != sender.device_id || sealed.device != identity.device_id {
        return Err(E2eeError::Malformed);
    }
    verify(
        sender,
        &channel_key_transcript(channel, sealed),
        &sealed.sig,
    )?;
    let eph: [u8; 32] = unb64_array(&sealed.eph)?;
    identity.unwrap(
        &eph,
        &[WrappedKey {
            device: sealed.device.clone(),
            key: sealed.key.clone(),
        }],
    )
}

fn reaction_cipher(
    message_key: &[u8; 32],
) -> Result<(XChaCha20Poly1305, Zeroizing<[u8; 32]>), E2eeError> {
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, message_key)
        .expand(REACTION_INFO, key.as_mut())
        .map_err(|_| E2eeError::Malformed)?;
    Ok((XChaCha20Poly1305::new(&(*key).into()), key))
}

/// The nonce of a reaction: fixed by its emoji, so the same emoji always seals the same way and
/// the server can count it without knowing which one it is.
fn reaction_nonce(key: &[u8; 32], padded: &[u8]) -> [u8; 24] {
    let digest = transcript(REACTION_INFO, &[key, padded]);
    let mut nonce = [0u8; 24];
    nonce.copy_from_slice(&digest[..24]);
    nonce
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// `emoji` as the server gets it for a message sealed with `message_key`.
pub fn seal_reaction(message_key: &str, emoji: &str) -> Result<String, E2eeError> {
    let message_key = decode_key(message_key)?;
    if emoji.len() >= REACTION_PADDING {
        return Err(E2eeError::Malformed);
    }
    let mut padded = emoji.as_bytes().to_vec();
    padded.resize(REACTION_PADDING, 0);
    let (cipher, key) = reaction_cipher(&message_key)?;
    let nonce = reaction_nonce(&key, &padded);
    let sealed = cipher
        .encrypt(&nonce.into(), padded.as_slice())
        .map_err(|_| E2eeError::Malformed)?;
    Ok(format!("{REACTION_PREFIX}{}{}", hex(&nonce), hex(&sealed)))
}

/// The emoji in a sealed reaction. `None` if it is not one this message's key sealed.
pub fn open_reaction(message_key: &str, token: &str) -> Option<String> {
    let message_key = decode_key(message_key).ok()?;
    let bytes = hex_decode(token.strip_prefix(REACTION_PREFIX)?)?;
    if bytes.len() < 24 {
        return None;
    }
    let (nonce, sealed) = bytes.split_at(24);
    let nonce: [u8; 24] = nonce.try_into().ok()?;
    let (cipher, key) = reaction_cipher(&message_key).ok()?;
    let padded = cipher.decrypt(&nonce.into(), sealed).ok()?;
    if reaction_nonce(&key, &padded) != nonce {
        return None;
    }
    let end = padded.iter().position(|b| *b == 0)?;
    String::from_utf8(padded[..end].to_vec()).ok()
}

/// Encrypts something kept on this device: `nonce || ciphertext`.
pub fn seal_local(key: &[u8; 32], plain: &[u8]) -> Result<Vec<u8>, E2eeError> {
    let nonce: [u8; 24] = random();
    let sealed = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: plain,
                aad: LOCAL_AAD,
            },
        )
        .map_err(|_| E2eeError::Malformed)?;
    Ok([nonce.as_slice(), &sealed].concat())
}

/// Undoes [`seal_local`].
pub fn open_local(key: &[u8; 32], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, E2eeError> {
    if sealed.len() < 24 {
        return Err(E2eeError::Malformed);
    }
    let (nonce, rest) = sealed.split_at(24);
    let nonce: [u8; 24] = nonce.try_into().map_err(|_| E2eeError::Malformed)?;
    XChaCha20Poly1305::new(&(*key).into())
        .decrypt(
            &nonce.into(),
            Payload {
                msg: rest,
                aad: LOCAL_AAD,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| E2eeError::Tampered)
}

/// Encrypts a file with a key of its own: `(sealed bytes, key, nonce)`.
pub fn seal_file(bytes: &[u8]) -> Result<(Vec<u8>, String, String), E2eeError> {
    let key = Zeroizing::new(random::<32>());
    let nonce: [u8; 24] = random();
    let sealed = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: bytes,
                aad: FILE_AAD,
            },
        )
        .map_err(|_| E2eeError::Malformed)?;
    Ok((sealed, b64(&*key), b64(&nonce)))
}

/// The nonce of piece `index`: the file's random 15-byte prefix, the index, and whether it is
/// the last piece. A piece moved, repeated or cut off then fails to open (the STREAM
/// construction); the key is the file's own, so prefixes never meet across files.
fn chunk_nonce(prefix: &[u8; 15], index: u64, last: bool) -> [u8; 24] {
    let mut nonce = [0u8; 24];
    nonce[..15].copy_from_slice(prefix);
    nonce[15..23].copy_from_slice(&index.to_be_bytes());
    nonce[23] = u8::from(last);
    nonce
}

/// How many pieces a file of `size` bytes is sealed in: at least one, so an empty file still
/// has its last piece.
pub fn chunk_count(size: u64, chunk: u32) -> u64 {
    size.div_ceil(u64::from(chunk.max(1))).max(1)
}

/// Encrypts a file in pieces of `chunk` bytes, each sealed on its own, so any part of it can be
/// fetched and opened without the rest: `(sealed bytes, key, nonce prefix)`. Piece `i` is at
/// `i * (chunk + CHUNK_TAG)` in the sealed bytes.
pub fn seal_file_chunked(bytes: &[u8], chunk: u32) -> Result<(Vec<u8>, String, String), E2eeError> {
    let key = Zeroizing::new(random::<32>());
    let prefix: [u8; 15] = random();
    let cipher = XChaCha20Poly1305::new(&(*key).into());
    let count = chunk_count(bytes.len() as u64, chunk);
    let mut sealed = Vec::with_capacity(bytes.len() + (count * CHUNK_TAG) as usize);
    for index in 0..count {
        let start = (index * u64::from(chunk)) as usize;
        let end = (start + chunk as usize).min(bytes.len());
        let nonce = chunk_nonce(&prefix, index, index + 1 == count);
        let piece = cipher
            .encrypt(
                &nonce.into(),
                Payload {
                    msg: &bytes[start..end],
                    aad: FILE_CHUNK_AAD,
                },
            )
            .map_err(|_| E2eeError::Malformed)?;
        sealed.extend_from_slice(&piece);
    }
    Ok((sealed, b64(&*key), b64(&prefix)))
}

/// Opens piece `index` of a file sealed by [`seal_file_chunked`]; `last` says whether it is the
/// file's last piece (from the file's size, which the message vouches for).
pub fn open_chunk(
    sealed: &[u8],
    key: &str,
    prefix: &str,
    index: u64,
    last: bool,
) -> Result<Vec<u8>, E2eeError> {
    let key = Zeroizing::new(unb64_array::<32>(key)?);
    let prefix: [u8; 15] = unb64_array(prefix)?;
    XChaCha20Poly1305::new(&(*key).into())
        .decrypt(
            &chunk_nonce(&prefix, index, last).into(),
            Payload {
                msg: sealed,
                aad: FILE_CHUNK_AAD,
            },
        )
        .map_err(|_| E2eeError::Tampered)
}

/// Opens a whole file sealed in pieces of `chunk` bytes, `size` bytes when open.
pub fn open_file_chunked(
    sealed: &[u8],
    key: &str,
    prefix: &str,
    chunk: u32,
    size: u64,
) -> Result<Vec<u8>, E2eeError> {
    let count = chunk_count(size, chunk);
    let step = u64::from(chunk) + CHUNK_TAG;
    if sealed.len() as u64 != size + count * CHUNK_TAG {
        return Err(E2eeError::Tampered);
    }
    let mut out = Vec::with_capacity(size as usize);
    for index in 0..count {
        let start = (index * step) as usize;
        let end = (start + step as usize).min(sealed.len());
        out.extend(open_chunk(
            &sealed[start..end],
            key,
            prefix,
            index,
            index + 1 == count,
        )?);
    }
    Ok(out)
}

pub fn open_file(sealed: &[u8], key: &str, nonce: &str) -> Result<Vec<u8>, E2eeError> {
    let key = Zeroizing::new(unb64_array::<32>(key)?);
    let nonce: [u8; 24] = unb64_array(nonce)?;
    XChaCha20Poly1305::new(&(*key).into())
        .decrypt(
            &nonce.into(),
            Payload {
                msg: sealed,
                aad: FILE_AAD,
            },
        )
        .map_err(|_| E2eeError::Tampered)
}

/// A number two people can compare over another channel: when it is the same on both sides, nobody
/// has put their own keys between them. It covers every device of the people in `keys`.
pub fn safety_number(keys: &[(Id, Vec<DeviceKeys>)]) -> String {
    let mut lines: Vec<String> = keys
        .iter()
        .flat_map(|(user, devices)| {
            devices
                .iter()
                .filter(|d| !d.revoked)
                .map(move |d| format!("{user}:{}", d.sign_key))
        })
        .collect();
    lines.sort();
    let mut digest = Sha256::digest(SAFETY).to_vec();
    for line in &lines {
        digest = Sha256::new()
            .chain_update(&digest)
            .chain_update(line.as_bytes())
            .finalize()
            .to_vec();
    }
    digest
        .as_chunks::<3>()
        .0
        .iter()
        .take(6)
        .map(|chunk| {
            let n = u32::from(chunk[0]) << 16 | u32::from(chunk[1]) << 8 | u32::from(chunk[2]);
            format!("{:05}", n % 100_000)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- who has which keys ----------------------------------------------------------------------

/// Whether a device's keys are what they claim: the ID fits the key, and the key signed itself to
/// this account.
pub fn device_is_valid(user: Id, device: &DeviceKeys) -> bool {
    let check = || -> Result<(), E2eeError> {
        let sign: [u8; 32] = unb64_array(&device.sign_key)?;
        let dh: [u8; 32] = unb64_array(&device.dh_key)?;
        if device_id(&sign) != device.device_id {
            return Err(E2eeError::Tampered);
        }
        verify(
            device,
            &transcript(DEVICE_SIG, &[&user.0.to_be_bytes(), &dh]),
            &device.signature,
        )
    };
    check().is_ok()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct KnownUser {
    /// Every device ever seen, for checking old messages.
    devices: BTreeMap<String, DeviceKeys>,
    /// Device IDs added since I was last told, waiting to be shown.
    #[serde(default)]
    unseen: BTreeSet<String>,
    /// I compared numbers with them: a new device of theirs holds my messages back until seen.
    #[serde(default)]
    verified: bool,
    /// When each device stopped being listed. It signs nothing after that.
    #[serde(default)]
    revoked_at: BTreeMap<String, i64>,
}

impl KnownUser {
    /// Whether a device I know, in use and not itself waiting to be shown, vouches for `device`.
    fn stands_for(&self, user: Id, device: &DeviceKeys) -> bool {
        let Some(vouch) = &device.vouch else {
            return false;
        };
        let signed = transcript(
            VOUCH_SIG,
            &[&user.0.to_be_bytes(), device.device_id.as_bytes()],
        );
        self.devices
            .get(&vouch.by)
            .filter(|by| !by.revoked && !self.unseen.contains(&by.device_id))
            .is_some_and(|by| verify(by, &signed, &vouch.signature).is_ok())
    }
}

/// The keys seen for each user on one instance (trust on first use), kept in a file so a server that
/// changes someone's keys later is noticed. Public keys only.
#[derive(Debug, Default)]
pub struct Directory {
    path: Option<PathBuf>,
    users: HashMap<Id, KnownUser>,
    /// When each user's devices were last asked for (not kept).
    fetched: HashMap<Id, i64>,
    /// Goes up whenever anyone's devices change, so voice knows to hand out keys again.
    revision: u64,
    /// The file could not be read and was set aside.
    damaged: bool,
    /// Seals the file, which says who this person talks to.
    wrap: Option<Zeroizing<[u8; 32]>>,
    saver: Saver,
}

impl Directory {
    /// [`Directory::load`], with the file sealed under `wrap`. One from before that still reads.
    pub fn load_sealed(path: Option<PathBuf>, wrap: Zeroizing<[u8; 32]>) -> Directory {
        Self::load_with(path, Some(wrap))
    }

    pub fn load(path: Option<PathBuf>) -> Directory {
        Self::load_with(path, None)
    }

    fn load_with(path: Option<PathBuf>, wrap: Option<Zeroizing<[u8; 32]>>) -> Directory {
        let decode = |bytes: &[u8]| -> Option<HashMap<Id, KnownUser>> {
            wrap.as_ref()
                .and_then(|wrap| open_local(wrap, bytes).ok())
                .and_then(|plain| serde_json::from_slice(&plain).ok())
                .or_else(|| serde_json::from_slice(bytes).ok())
        };
        let (users, path, damaged) = match path {
            None => (None, None, false),
            Some(path) => match crate::disk::read_kept(&path) {
                Ok(Some(bytes)) => match decode(&bytes) {
                    Some(users) => (Some(users), Some(path), false),
                    // Starting over silently would make everyone a first contact again: the file
                    // is set aside for a look, and said.
                    None => match crate::disk::set_aside(&path) {
                        Ok(()) => (None, Some(path), true),
                        Err(err) => {
                            tracing::warn!(
                                "known encryption keys in {} are unreadable and could not be \
                                 set aside ({err}); keys seen now are only kept until Hermes \
                                 closes",
                                path.display()
                            );
                            (None, None, true)
                        }
                    },
                },
                Ok(None) => (None, Some(path), false),
                // Saving over a file that could not be read would lose what it pins.
                Err(err) => {
                    tracing::warn!(
                        "known encryption keys in {} could not be read ({err}); keys seen now are \
                         only kept until Hermes closes",
                        path.display()
                    );
                    (None, None, false)
                }
            },
        };
        Directory {
            path,
            users: users.unwrap_or_default(),
            fetched: HashMap::new(),
            revision: 0,
            damaged,
            wrap,
            saver: Saver::default(),
        }
    }

    pub fn damaged(&self) -> bool {
        self.damaged
    }

    /// Whether I have compared numbers with `user`.
    pub fn is_verified(&self, user: Id) -> bool {
        self.users.get(&user).is_some_and(|u| u.verified)
    }

    pub fn set_verified(&mut self, user: Id, verified: bool) {
        let entry = self.users.entry(user).or_default();
        if entry.verified != verified {
            entry.verified = verified;
            self.save();
        }
    }

    /// Whether `device` had stopped being listed by the time `at`.
    pub fn revoked_before(&self, user: Id, device: &str, at: i64) -> bool {
        self.users
            .get(&user)
            .and_then(|u| u.revoked_at.get(device))
            .is_some_and(|revoked| *revoked < at)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Hands the file's new contents to the saver: called with the directory locked, which must
    /// not wait for the disk.
    fn save(&self) {
        if let Some(path) = &self.path {
            let written = serde_json::to_vec_pretty(&self.users).map(|plain| match &self.wrap {
                Some(wrap) => seal_local(wrap, &plain).unwrap_or_default(),
                None => plain,
            });
            match written {
                Ok(bytes) if !bytes.is_empty() => self.saver.save(path, bytes),
                Ok(_) => tracing::warn!("known encryption keys not saved"),
                Err(err) => tracing::warn!("known encryption keys not saved: {err}"),
            }
        }
    }

    /// Waits until every change so far is on the disk.
    pub fn flush(&self) {
        self.saver.flush();
    }

    /// Takes in what the server says `user`'s devices are. Keys that do not check out are dropped.
    /// The first devices seen for someone are simply pinned; later ones count as unseen.
    pub fn update(&mut self, user: Id, devices: Vec<DeviceKeys>, now: i64) {
        self.fetched.insert(user, now);
        let entry = self.users.entry(user).or_default();
        let first_contact = entry.devices.is_empty();
        let mut changed = false;
        let live: BTreeSet<&str> = devices
            .iter()
            .filter(|d| !d.revoked)
            .map(|d| d.device_id.as_str())
            .collect();
        // A device the server no longer lists is not sent to any more.
        for (id, device) in &mut entry.devices {
            let revoked = !live.contains(id.as_str());
            if device.revoked != revoked {
                device.revoked = revoked;
                changed = true;
                if revoked {
                    entry.revoked_at.insert(id.clone(), now);
                } else {
                    // A device that signs in again comes back with the key it had: the same
                    // device, so no news (a notice on every sign-in teaches people to wave real
                    // ones through). A new key is a new ID, and that is news below.
                    entry.revoked_at.remove(id);
                }
            }
        }
        for device in &devices {
            if !device_is_valid(user, device) {
                tracing::warn!("ignoring invalid encryption keys of user {user}");
                continue;
            }
            match entry.devices.get(&device.device_id) {
                // An ID is a hash of the key, so a known ID with another key cannot pass the check
                // above.
                Some(_) => {}
                None => {
                    if !first_contact && !device.revoked {
                        entry.unseen.insert(device.device_id.clone());
                    }
                    entry
                        .devices
                        .insert(device.device_id.clone(), device.clone());
                    changed = true;
                }
            }
        }
        // Someone's account key that a device I know of theirs stands for is no stranger.
        let vouched: Vec<String> = devices
            .iter()
            .filter(|d| entry.unseen.contains(&d.device_id) && entry.stands_for(user, d))
            .map(|d| d.device_id.clone())
            .collect();
        for id in vouched {
            entry.unseen.remove(&id);
            changed = true;
        }
        if changed {
            self.revision += 1;
            self.save();
        }
    }

    /// When `user`'s devices were last asked for.
    pub fn fetched_at(&self, user: Id) -> Option<i64> {
        self.fetched.get(&user).copied()
    }

    pub fn device(&self, user: Id, device: &str) -> Option<&DeviceKeys> {
        self.users.get(&user)?.devices.get(device)
    }

    /// Who to encrypt to: the devices in use.
    pub fn live_devices(&self, user: Id) -> Vec<DeviceKeys> {
        self.users.get(&user).map_or_else(Vec::new, |u| {
            u.devices.values().filter(|d| !d.revoked).cloned().collect()
        })
    }

    /// Whether `device` was known before, or came with the first contact.
    pub fn is_familiar(&self, user: Id, device: &str) -> bool {
        self.users
            .get(&user)
            .is_some_and(|u| u.devices.contains_key(device) && !u.unseen.contains(device))
    }

    /// New devices of `user` I have not been told about yet.
    pub fn unseen(&self, user: Id) -> usize {
        self.users.get(&user).map_or(0, |u| u.unseen.len())
    }

    pub fn unseen_ids(&self, user: Id) -> Vec<String> {
        (self.users.get(&user)).map_or_else(Vec::new, |u| u.unseen.iter().cloned().collect())
    }

    /// I have been told about `user`'s new devices.
    pub fn acknowledge(&mut self, user: Id) {
        if let Some(entry) = self.users.get_mut(&user)
            && !entry.unseen.is_empty()
        {
            entry.unseen.clear();
            self.save();
        }
    }
}

/// Writes a directory's file on a thread of its own, so a change never waits for the disk while
/// the directory is locked (from async tasks and the UI thread). Writes happen one at a time and
/// always take the newest contents, so a later change is never overwritten by an earlier one. A
/// write under way finishes even if the directory goes meanwhile; dropping one never waits.
#[derive(Debug, Default)]
struct Saver {
    state: Arc<(Mutex<SaveState>, Condvar)>,
}

#[derive(Debug, Default)]
struct SaveState {
    /// The newest contents not written yet.
    pending: Option<Vec<u8>>,
    /// A thread is writing (or about to).
    writing: bool,
}

impl Saver {
    fn save(&self, path: &Path, bytes: Vec<u8>) {
        let (lock, _) = &*self.state;
        let mut state = lock.lock_any();
        state.pending = Some(bytes);
        if state.writing {
            return;
        }
        state.writing = true;
        drop(state);
        let (shared, owned) = (self.state.clone(), path.to_owned());
        let spawned = std::thread::Builder::new()
            .name("hermes-e2ee-save".into())
            .spawn(move || write_pending(&shared, &owned));
        if let Err(err) = spawned {
            tracing::warn!("no thread for saving known encryption keys ({err}); saving here");
            write_pending(&self.state, path);
        }
    }

    fn flush(&self) {
        let (lock, done) = &*self.state;
        let mut state = lock.lock_any();
        while state.writing {
            state = done.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

fn write_pending(shared: &(Mutex<SaveState>, Condvar), path: &Path) {
    let (lock, done) = shared;
    loop {
        let bytes = {
            let mut state = lock.lock_any();
            match state.pending.take() {
                Some(bytes) => bytes,
                None => {
                    state.writing = false;
                    done.notify_all();
                    return;
                }
            }
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Durable: pins lost to a power cut would be trusted on first use again.
        let options = WriteOptions {
            durable: true,
            private: false,
        };
        if let Err(err) = write_atomic_with(path, &bytes, options) {
            tracing::warn!("known encryption keys not saved: {err}");
        }
    }
}

// ---- voice ------------------------------------------------------------------------------------

fn voice_transcript(
    channel: Id,
    from: Id,
    to: Id,
    generation: u8,
    device: &str,
    eph: &str,
    keys: &[WrappedKey],
) -> Vec<u8> {
    let mut list = Vec::new();
    for key in keys {
        list.extend_from_slice(key.device.as_bytes());
        list.push(0);
        list.extend_from_slice(key.key.as_bytes());
        list.push(0);
    }
    transcript(
        VOICE_SIG,
        &[
            &[VERSION, generation],
            &channel.0.to_be_bytes(),
            &from.0.to_be_bytes(),
            &to.0.to_be_bytes(),
            device.as_bytes(),
            eph.as_bytes(),
            &list,
        ],
    )
}

/// Seals my sender key for `to`'s devices.
pub fn seal_voice_key(
    identity: &Identity,
    channel: Id,
    from: Id,
    to: Id,
    devices: &[DeviceKeys],
    generation: u8,
    seed: &[u8; 32],
) -> Result<VoiceKey, E2eeError> {
    let (eph, keys) = wrap_for(seed, devices)?;
    let eph = b64(&eph);
    let signature = identity.sign.sign(&voice_transcript(
        channel,
        from,
        to,
        generation,
        &identity.device_id,
        &eph,
        &keys,
    ));
    Ok(VoiceKey {
        v: VERSION,
        generation,
        device: identity.device_id.clone(),
        eph,
        keys,
        sig: b64(&signature.to_bytes()),
    })
}

/// Checks and opens someone's sender key. `sender` is the pinned device it names.
pub fn open_voice_key(
    identity: &Identity,
    channel: Id,
    from: Id,
    to: Id,
    sender: &DeviceKeys,
    key: &VoiceKey,
) -> Result<Zeroizing<[u8; 32]>, E2eeError> {
    if key.v != VERSION || key.device != sender.device_id {
        return Err(E2eeError::Malformed);
    }
    verify(
        sender,
        &voice_transcript(
            channel,
            from,
            to,
            key.generation,
            &key.device,
            &key.eph,
            &key.keys,
        ),
        &key.sig,
    )?;
    let eph: [u8; 32] = unb64_array(&key.eph)?;
    identity.unwrap(&eph, &key.keys)
}

/// The keys derived from one sender key: nonces count separately for each.
#[derive(Clone)]
struct StreamKeys {
    voice: ChaCha20Poly1305,
    share: ChaCha20Poly1305,
    video: ChaCha20Poly1305,
    camera: ChaCha20Poly1305,
    /// Tells keys apart without giving them away.
    id: [u8; 16],
}

impl StreamKeys {
    fn derive(seed: &[u8; 32]) -> StreamKeys {
        let hk = Hkdf::<Sha256>::new(None, seed);
        let key = |label: &[u8]| {
            let mut out = Zeroizing::new([0u8; 32]);
            hk.expand(label, out.as_mut())
                .expect("32 bytes is a valid length");
            ChaCha20Poly1305::new(&(*out).into())
        };
        let mut id = [0u8; 16];
        hk.expand(b"hermes-e2ee/v1/voice-key-id", &mut id)
            .expect("16 bytes is a valid length");
        StreamKeys {
            id,
            voice: key(b"hermes-e2ee/v1/voice"),
            share: key(b"hermes-e2ee/v1/share-audio"),
            video: key(b"hermes-e2ee/v1/video"),
            camera: key(b"hermes-e2ee/v1/camera"),
        }
    }

    fn of(&self, stream: Stream) -> &ChaCha20Poly1305 {
        match stream {
            Stream::Voice => &self.voice,
            Stream::Share => &self.share,
            Stream::Video => &self.video,
            Stream::Camera => &self.camera,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stream {
    Voice,
    Share,
    Video,
    Camera,
}

impl Stream {
    /// Which video a frame header says it is. The type is sealed with the frame, so the server
    /// cannot pass a camera off as a screen.
    fn of_video(header: &[u8; VIDEO_HEADER_LEN]) -> Stream {
        match header[0] & 0x0f {
            hermes_proto::voice::PACKET_TYPE_CAMERA => Stream::Camera,
            _ => Stream::Video,
        }
    }
}

impl From<AudioKind> for Stream {
    fn from(kind: AudioKind) -> Stream {
        match kind {
            AudioKind::Voice => Stream::Voice,
            AudioKind::Share => Stream::Share,
        }
    }
}

/// My sender key: a counter per stream, so a nonce is never used twice under a key.
struct SendKey {
    generation: u8,
    keys: StreamKeys,
    counters: [u64; 4],
}

impl SendKey {
    /// `[generation][48-bit counter]` and the nonce made from them.
    fn next(&mut self, stream: Stream) -> ([u8; SEAL_PREFIX], [u8; 12]) {
        let slot = &mut self.counters[stream as usize];
        let counter = *slot;
        *slot += 1;
        let mut prefix = [0u8; SEAL_PREFIX];
        prefix[0] = self.generation;
        prefix[1..].copy_from_slice(&counter.to_be_bytes()[2..]);
        (prefix, nonce_of(&prefix))
    }
}

fn nonce_of(prefix: &[u8; SEAL_PREFIX]) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[5..].copy_from_slice(prefix);
    nonce
}

/// The sender keys of one voice session: mine, and those the others sent me.
#[derive(Default)]
pub struct VoiceCrypto {
    send: Option<SendKey>,
    /// By participant, then generation.
    recv: HashMap<u16, BTreeMap<u8, StreamKeys>>,
    next_generation: u8,
    seen: std::sync::Mutex<Seen>,
}

/// What has been received, by key and stream. Not by participant and generation: whoever joins
/// again may get both a second time, and their new packets are no repeats. It is kept when a key
/// goes, so that a recorded key and what was said with it cannot be played again.
#[derive(Default)]
struct Seen {
    windows: HashMap<([u8; 16], u8), ReplayWindow>,
    /// The oldest first.
    order: std::collections::VecDeque<([u8; 16], u8)>,
}

/// How many keys and streams are remembered.
const SEEN_KEPT: usize = 4096;

/// Which recent packet numbers of a stream have been seen, so that one recorded earlier cannot be
/// played again.
#[derive(Debug, Default)]
struct ReplayWindow {
    started: bool,
    highest: u64,
    /// Bit `n`: `highest - n` has been seen.
    recent: u128,
}

impl ReplayWindow {
    /// Whether `counter` is new; if so it now counts as seen.
    fn accept(&mut self, counter: u64) -> bool {
        if !self.started {
            self.started = true;
            self.highest = counter;
            self.recent = 1;
            return true;
        }
        if counter > self.highest {
            let ahead = counter - self.highest;
            self.recent = if ahead >= 128 {
                0
            } else {
                self.recent << ahead
            };
            self.recent |= 1;
            self.highest = counter;
            return true;
        }
        let back = self.highest - counter;
        if back >= 128 {
            return false;
        }
        let bit = 1u128 << back;
        let new = self.recent & bit == 0;
        self.recent |= bit;
        new
    }
}

impl VoiceCrypto {
    /// Whether this packet of the stream with these keys has not been seen before.
    fn fresh(&self, keys: &StreamKeys, stream: Stream, prefix: &[u8; SEAL_PREFIX]) -> bool {
        let mut counter = [0u8; 8];
        counter[2..].copy_from_slice(&prefix[1..]);
        let of = (keys.id, stream as u8);
        let mut seen = self.seen.lock_any();
        if !seen.windows.contains_key(&of) {
            seen.order.push_back(of);
            if seen.order.len() > SEEN_KEPT
                && let Some(old) = seen.order.pop_front()
            {
                seen.windows.remove(&old);
            }
        }
        (seen.windows.entry(of).or_default()).accept(u64::from_be_bytes(counter))
    }
}

impl std::fmt::Debug for VoiceCrypto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceCrypto")
            .field("keyed", &self.recv.len())
            .finish_non_exhaustive()
    }
}

/// What the server may see of a voice datagram: its type and timing. Who sent it is what it fills
/// in itself, and loudness travels inside.
fn audio_aad(kind: AudioKind, header: &AudioHeader, prefix: &[u8; SEAL_PREFIX]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(16);
    aad.push(match kind {
        AudioKind::Voice => 1,
        AudioKind::Share => 3,
    });
    aad.extend_from_slice(&header.timestamp.to_be_bytes());
    aad.extend_from_slice(&header.sequence.to_be_bytes());
    aad.extend_from_slice(prefix);
    aad
}

impl VoiceCrypto {
    /// A new room or connection: nobody's keys carry over.
    pub fn reset(&mut self) {
        self.send = None;
        self.recv.clear();
    }

    /// A new random sender key: `(generation, seed)`, to send around before [`Self::use_key`].
    pub fn new_key(&mut self) -> (u8, Zeroizing<[u8; 32]>) {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        (generation, Zeroizing::new(random()))
    }

    /// Starts sending with this key.
    pub fn use_key(&mut self, generation: u8, seed: &[u8; 32]) {
        self.send = Some(SendKey {
            generation,
            keys: StreamKeys::derive(seed),
            counters: [0; 4],
        });
    }

    /// Whether I can send yet.
    pub fn has_key(&self) -> bool {
        self.send.is_some()
    }

    pub fn add_received(&mut self, participant: u16, generation: u8, seed: &[u8; 32]) {
        let keys = self.recv.entry(participant).or_default();
        keys.insert(generation, StreamKeys::derive(seed));
        // The newest few, by age: generations wrap, so "older" is counted back from this one.
        keys.retain(|g, _| generation.wrapping_sub(*g) < KEPT_GENERATIONS);
    }

    pub fn remove_participant(&mut self, participant: u16) {
        self.recv.remove(&participant);
    }

    /// Whether `participant`'s key has arrived.
    pub fn has_key_of(&self, participant: u16) -> bool {
        self.recv.contains_key(&participant)
    }

    /// Seals a plain datagram from the audio engine for the wire. Who hears it and how loud are
    /// taken out of the clear header; `None` while I have no key.
    pub fn seal_audio(&mut self, datagram: &[u8]) -> Option<Vec<u8>> {
        let (kind, header, opus) = AudioHeader::decode_any(datagram).ok()?;
        let send = self.send.as_mut()?;
        let (prefix, nonce) = send.next(kind.into());
        let mut plain = Vec::with_capacity(opus.len() + VOICE_PADDING + 3);
        plain.push(u8::from(header.voice_active));
        plain.push(header.audio_level);
        plain.extend_from_slice(&(opus.len() as u16).to_be_bytes());
        plain.extend_from_slice(opus);
        // Never over the size the server takes; the frame goes unpadded in that rare case.
        let padded = plain.len().next_multiple_of(VOICE_PADDING);
        if HEADER_LEN + SEAL_PREFIX + padded + TAG_LEN <= MAX_DATAGRAM {
            plain.resize(padded, 0);
        }
        let aad = audio_aad(kind, &header, &prefix);
        let sealed = send
            .keys
            .of(kind.into())
            .encrypt(
                &nonce.into(),
                Payload {
                    msg: &plain,
                    aad: &aad,
                },
            )
            .ok()?;
        let clear = AudioHeader {
            voice_active: true,
            sender_id: 0,
            timestamp: header.timestamp,
            sequence: header.sequence,
            audio_level: hermes_proto::voice::LEVEL_SILENT,
        };
        let mut body = Vec::with_capacity(SEAL_PREFIX + sealed.len());
        body.extend_from_slice(&prefix);
        body.extend_from_slice(&sealed);
        Some(clear.encode_as(kind, &body))
    }

    /// Opens a datagram from the wire into the plain form the audio engine takes. `None`: no key
    /// yet, or it does not check out; either way it is not played.
    pub fn open_audio(&self, datagram: &[u8]) -> Option<(AudioKind, u16, Vec<u8>)> {
        let (kind, header, body) = AudioHeader::decode_any(datagram).ok()?;
        let prefix: &[u8; SEAL_PREFIX] = body.get(..SEAL_PREFIX)?.try_into().ok()?;
        let keys = self.recv.get(&header.sender_id)?.get(&prefix[0])?;
        let aad = audio_aad(kind, &header, prefix);
        let plain = keys
            .of(kind.into())
            .decrypt(
                &nonce_of(prefix).into(),
                Payload {
                    msg: &body[SEAL_PREFIX..],
                    aad: &aad,
                },
            )
            .ok()?;
        if !self.fresh(keys, kind.into(), prefix) {
            return None;
        }
        let len = u16::from_be_bytes([*plain.get(2)?, *plain.get(3)?]) as usize;
        let opus = plain.get(4..4 + len)?;
        let open = AudioHeader {
            voice_active: plain[0] != 0,
            sender_id: header.sender_id,
            timestamp: header.timestamp,
            sequence: header.sequence,
            audio_level: plain[1],
        };
        Some((kind, header.sender_id, open.encode_as(kind, opus)))
    }

    /// Seals a screen share or camera frame (`header` in clear, as the server needs it to forward).
    pub fn seal_video(&mut self, header: &[u8; VIDEO_HEADER_LEN], frame: &[u8]) -> Option<Vec<u8>> {
        let send = self.send.as_mut()?;
        let stream = Stream::of_video(header);
        let (prefix, nonce) = send.next(stream);
        let mut aad = video_aad(header);
        aad.extend_from_slice(&prefix);
        let sealed = send
            .keys
            .of(stream)
            .encrypt(
                &nonce.into(),
                Payload {
                    msg: frame,
                    aad: &aad,
                },
            )
            .ok()?;
        let mut out = Vec::with_capacity(VIDEO_HEADER_LEN + SEAL_PREFIX + sealed.len());
        out.extend_from_slice(header);
        out.extend_from_slice(&prefix);
        out.extend_from_slice(&sealed);
        Some(out)
    }

    /// Opens a screen share or camera frame: `data` is everything after the header.
    pub fn open_video(
        &self,
        sender: u16,
        header: &[u8; VIDEO_HEADER_LEN],
        data: &[u8],
    ) -> Option<Vec<u8>> {
        let prefix: &[u8; SEAL_PREFIX] = data.get(..SEAL_PREFIX)?.try_into().ok()?;
        let keys = self.recv.get(&sender)?.get(&prefix[0])?;
        let mut aad = video_aad(header);
        aad.extend_from_slice(prefix);
        let stream = Stream::of_video(header);
        let frame = keys
            .of(stream)
            .decrypt(
                &nonce_of(prefix).into(),
                Payload {
                    msg: &data[SEAL_PREFIX..],
                    aad: &aad,
                },
            )
            .ok()?;
        self.fresh(keys, stream, prefix).then_some(frame)
    }
}

/// The frame header without the sender ID, which the server fills in.
fn video_aad(header: &[u8; VIDEO_HEADER_LEN]) -> Vec<u8> {
    let mut aad = header.to_vec();
    aad[2] = 0;
    aad[3] = 0;
    aad
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_proto::voice::{AudioHeader, set_sender_id, set_video_sender_id};

    const ALICE: Id = Id(1);
    const BOB: Id = Id(2);
    const EVE: Id = Id(3);
    const CHANNEL: Id = Id(100);

    fn inner(text: &str) -> Inner {
        Inner {
            content: text.to_owned(),
            ..Inner::default()
        }
    }

    #[test]
    fn a_message_opens_for_every_device_it_was_sealed_for_and_nobody_else() {
        let (alice, bob, bob2, eve) = (
            Identity::generate(),
            Identity::generate(),
            Identity::generate(),
            Identity::generate(),
        );
        let devices = [alice.public(ALICE), bob.public(BOB), bob2.public(BOB)];
        let env = seal_message(&alice, ALICE, CHANNEL, &devices, &inner("hello")).unwrap();
        assert!(!serde_json::to_string(&env).unwrap().contains("hello"));
        let sender = alice.public(ALICE);
        for reader in [&alice, &bob, &bob2] {
            let open = open_message(reader, ALICE, CHANNEL, &sender, &env).unwrap();
            assert_eq!(open.content, "hello");
        }
        assert_eq!(
            open_message(&eve, ALICE, CHANNEL, &sender, &env),
            Err(E2eeError::NotForThisDevice)
        );
    }

    #[test]
    fn a_letter_opens_with_the_channels_key_and_nothing_else() {
        const BOT: Id = Id(9);
        let bot = Identity::generate();
        let sender = bot.public(BOT);
        let key = new_channel_key();
        let to = letterbox(&key, CHANNEL, 3);
        let env = seal_letter(&bot, BOT, CHANNEL, &to, &inner("hello")).unwrap();
        assert!(!serde_json::to_string(&env).unwrap().contains("hello"));
        let open = |channel, author, env: &Envelope, key: &[u8; 32]| {
            open_channel_message(author, channel, &sender, env, key).map(|(i, _)| i.content)
        };
        assert_eq!(open(CHANNEL, BOT, &env, &key).unwrap(), "hello");
        // Another key, channel or author.
        assert!(open(CHANNEL, BOT, &env, &new_channel_key()).is_err());
        assert!(open(Id(101), BOT, &env, &key).is_err());
        assert!(open(CHANNEL, BOB, &env, &key).is_err());
        // The public half opens nothing, not even as a key.
        let public: [u8; 32] = unb64_array(&to.key).unwrap();
        assert!(open(CHANNEL, BOT, &env, &public).is_err());
        // Another number, or passed off as a member's own message.
        for change in [
            |e: &mut Envelope| e.epoch = Some(4),
            |e: &mut Envelope| e.v = VERSION,
            |e: &mut Envelope| e.eph = b64(&random::<32>()),
            |e: &mut Envelope| e.keys[0].device = "x".into(),
        ] {
            let mut changed = env.clone();
            change(&mut changed);
            assert!(open(CHANNEL, BOT, &changed, &key).is_err());
        }
        let member = seal_channel_message(&bot, BOT, CHANNEL, 3, &key, &inner("x")).unwrap();
        let mut changed = member.clone();
        changed.v = LETTERBOX_VERSION;
        assert!(open(CHANNEL, BOT, &member, &key).is_ok());
        assert!(open(CHANNEL, BOT, &changed, &key).is_err());
    }

    #[test]
    fn a_letterbox_is_the_same_for_every_member_and_stays_the_same() {
        let key = [7u8; 32];
        let one = letterbox(&key, CHANNEL, 1);
        assert_eq!(one, letterbox(&key, CHANNEL, 1));
        assert_ne!(one.key, letterbox(&key, CHANNEL, 2).key);
        assert_ne!(one.key, letterbox(&key, Id(101), 1).key);
        // Fixed: if this changes, bots and members no longer understand each other.
        assert_eq!(one.key, "wmos/qYfThDjcxgNz0jrYLmt8jF+asrROH0QE6oQB2w=");
        let alice = Identity::generate();
        let signed = sign_letterbox(&alice, ALICE, CHANNEL, 1, &key);
        let by = alice.public(ALICE);
        assert!(letterbox_is_signed(CHANNEL, &signed, &by));
        assert!(!letterbox_is_signed(Id(101), &signed, &by));
        let other = Identity::generate().public(ALICE);
        assert!(!letterbox_is_signed(CHANNEL, &signed, &other));
        let mut swapped = signed.clone();
        swapped.letterbox.key = letterbox(&[8; 32], CHANNEL, 1).key;
        assert!(!letterbox_is_signed(CHANNEL, &swapped, &by));
    }

    #[test]
    fn mail_to_a_bot_is_only_that() {
        const BOT: Id = Id(9);
        let (alice, bot, eve) = (
            Identity::generate(),
            Identity::generate(),
            Identity::generate(),
        );
        let from = alice.public(ALICE);
        let to = [bot.public(BOT)];
        let body = inner("/roll 20");
        let env = seal_bot_mail(&alice, BotMail::Call, ALICE, BOT, CHANNEL, &to, &body).unwrap();
        let open = |who: &Identity, mail, author, bot, channel| {
            open_bot_mail::<Inner>(who, mail, author, bot, channel, &from, &env)
        };
        assert_eq!(
            open(&bot, BotMail::Call, ALICE, BOT, CHANNEL).unwrap(),
            body
        );
        assert!(open(&eve, BotMail::Call, ALICE, BOT, CHANNEL).is_err());
        assert!(open(&bot, BotMail::Reply, ALICE, BOT, CHANNEL).is_err());
        assert!(open(&bot, BotMail::Call, BOB, BOT, CHANNEL).is_err());
        assert!(open(&bot, BotMail::Call, ALICE, EVE, CHANNEL).is_err());
        assert!(open(&bot, BotMail::Call, ALICE, BOT, Id(101)).is_err());
        // Never a message.
        assert!(open_message(&bot, ALICE, CHANNEL, &from, &env).is_err());
        assert_eq!(
            seal_bot_mail(&alice, BotMail::Call, ALICE, BOT, CHANNEL, &[], &body),
            Err(E2eeError::NoDevices(BOT))
        );
    }

    #[test]
    fn an_owner_stands_for_a_bots_keys() {
        const BOT: Id = Id(9);
        let (owner, bot, eve) = (
            Identity::generate(),
            Identity::generate(),
            Identity::generate(),
        );
        let mut keys = bot.public(BOT);
        assert!(!bot_is_vouched(ALICE, BOT, &keys, &owner.public(ALICE)));
        keys.vouch = Some(owner.vouch_for_bot(ALICE, BOT, &keys.device_id));
        assert!(bot_is_vouched(ALICE, BOT, &keys, &owner.public(ALICE)));
        assert!(!bot_is_vouched(BOB, BOT, &keys, &owner.public(ALICE)));
        assert!(!bot_is_vouched(ALICE, BOT, &keys, &eve.public(ALICE)));
        let mut swapped = eve.public(BOT);
        swapped.vouch = keys.vouch.clone();
        assert!(!bot_is_vouched(ALICE, BOT, &swapped, &owner.public(ALICE)));
    }

    #[test]
    fn nothing_about_a_message_can_be_changed_unnoticed() {
        let (alice, bob, eve) = (
            Identity::generate(),
            Identity::generate(),
            Identity::generate(),
        );
        let devices = [alice.public(ALICE), bob.public(BOB)];
        let env = seal_message(&alice, ALICE, CHANNEL, &devices, &inner("hello")).unwrap();
        let sender = alice.public(ALICE);
        let open = |env: &Envelope| open_message(&bob, ALICE, CHANNEL, &sender, env);
        assert!(open(&env).is_ok());

        // Moved to another channel, or passed off as someone else's.
        assert_eq!(
            open_message(&bob, ALICE, Id(101), &sender, &env),
            Err(E2eeError::Tampered)
        );
        assert_eq!(
            open_message(&bob, EVE, CHANNEL, &sender, &env),
            Err(E2eeError::Tampered)
        );
        // Every field is covered by the signature.
        let mut bad = env.clone();
        bad.ciphertext = b64(&[0u8; 256]);
        assert_eq!(open(&bad), Err(E2eeError::Tampered));
        let mut bad = env.clone();
        bad.nonce = b64(&[9u8; 24]);
        assert_eq!(open(&bad), Err(E2eeError::Tampered));
        let mut bad = env.clone();
        bad.keys[1].key = b64(&[1u8; 48]);
        assert_eq!(open(&bad), Err(E2eeError::Tampered));
        let mut bad = env.clone();
        bad.keys.remove(0);
        assert_eq!(open(&bad), Err(E2eeError::Tampered));
        // A server that signs with a device of its own is caught by the pin: the sender is looked
        // up by the author's pinned devices, and its signature does not fit another's key.
        let forged = seal_message(&eve, ALICE, CHANNEL, &devices, &inner("forged")).unwrap();
        assert!(open(&forged).is_err());
        let mut relabelled = forged;
        relabelled.device = sender.device_id.clone();
        assert_eq!(open(&relabelled), Err(E2eeError::Tampered));
    }

    #[test]
    fn message_sizes_are_padded() {
        let alice = Identity::generate();
        let devices = [alice.public(ALICE)];
        let size = |text: &str| {
            seal_message(&alice, ALICE, CHANNEL, &devices, &inner(text))
                .unwrap()
                .ciphertext
                .len()
        };
        assert_eq!(size("a"), size("a little longer"));
    }

    #[test]
    fn identities_survive_being_stored() {
        let identity = Identity::generate();
        let again = Identity::from_secret(&identity.to_secret()).unwrap();
        assert_eq!(identity.public(ALICE), again.public(ALICE));
        assert!(Identity::from_secret("nonsense").is_none());
    }

    #[test]
    fn files_need_their_key_and_cannot_be_changed() {
        let (sealed, key, nonce) = seal_file(b"secret file").unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"secret"));
        assert_eq!(open_file(&sealed, &key, &nonce).unwrap(), b"secret file");
        let mut bad = sealed.clone();
        bad[0] ^= 1;
        assert_eq!(open_file(&bad, &key, &nonce), Err(E2eeError::Tampered));
        let (_, other, _) = seal_file(b"x").unwrap();
        assert_eq!(open_file(&sealed, &other, &nonce), Err(E2eeError::Tampered));
    }

    /// Pieces of 4 bytes: 10 bytes are pieces 0, 1 and a last one of 2.
    fn pieces(sealed: &[u8]) -> Vec<&[u8]> {
        sealed.chunks(4 + CHUNK_TAG as usize).collect()
    }

    #[test]
    fn a_file_sealed_in_pieces_opens_whole_and_piece_by_piece() {
        let (sealed, key, prefix) = seal_file_chunked(b"0123456789", 4).unwrap();
        assert_eq!(sealed.len(), 10 + 3 * CHUNK_TAG as usize);
        assert_eq!(
            open_file_chunked(&sealed, &key, &prefix, 4, 10).unwrap(),
            b"0123456789"
        );
        let p = pieces(&sealed);
        assert_eq!(open_chunk(p[1], &key, &prefix, 1, false).unwrap(), b"4567");
        assert_eq!(open_chunk(p[2], &key, &prefix, 2, true).unwrap(), b"89");
        // An empty file is one empty last piece.
        let (empty, key2, prefix2) = seal_file_chunked(b"", 4).unwrap();
        assert_eq!(
            open_file_chunked(&empty, &key2, &prefix2, 4, 0).unwrap(),
            b""
        );
    }

    #[test]
    fn pieces_cannot_be_moved_cut_off_or_changed() {
        let (sealed, key, prefix) = seal_file_chunked(b"0123456789", 4).unwrap();
        let p = pieces(&sealed);
        // Moved: piece 1 read as piece 0.
        assert_eq!(
            open_chunk(p[1], &key, &prefix, 0, false),
            Err(E2eeError::Tampered)
        );
        // Cut off: a middle piece passed off as the last.
        assert_eq!(
            open_chunk(p[1], &key, &prefix, 1, true),
            Err(E2eeError::Tampered)
        );
        let short = &sealed[..2 * (4 + CHUNK_TAG as usize)];
        assert_eq!(
            open_file_chunked(short, &key, &prefix, 4, 8),
            Err(E2eeError::Tampered)
        );
        // Changed.
        let mut bad = sealed.clone();
        bad[5] ^= 1;
        assert_eq!(
            open_file_chunked(&bad, &key, &prefix, 4, 10),
            Err(E2eeError::Tampered)
        );
        // A whole-file key and nonce do not open pieces, nor the other way round.
        assert!(open_file(&sealed, &key, &prefix).is_err());
    }

    #[test]
    fn devices_must_prove_their_keys() {
        let bob = Identity::generate();
        let good = bob.public(BOB);
        assert!(device_is_valid(BOB, &good));
        assert!(!device_is_valid(EVE, &good), "signed for another account");
        let mut swapped = good.clone();
        swapped.dh_key = Identity::generate().public(BOB).dh_key;
        assert!(
            !device_is_valid(BOB, &swapped),
            "someone else's encryption key"
        );
        let mut claimed = Identity::generate().public(BOB);
        claimed.device_id = good.device_id.clone();
        assert!(!device_is_valid(BOB, &claimed), "someone else's device ID");
    }

    #[test]
    fn the_directory_pins_first_keys_and_reports_new_ones() {
        let mut dir = Directory::load(None);
        let (one, two) = (Identity::generate(), Identity::generate());
        dir.update(BOB, vec![one.public(BOB)], 1);
        assert_eq!(dir.unseen(BOB), 0, "the first keys seen are simply trusted");
        assert_eq!(dir.live_devices(BOB).len(), 1);
        let before = dir.revision();

        // Asking again changes nothing.
        dir.update(BOB, vec![one.public(BOB)], 2);
        assert_eq!(dir.revision(), before);

        // A later device is reported, and used.
        dir.update(BOB, vec![one.public(BOB), two.public(BOB)], 3);
        assert_eq!(dir.unseen(BOB), 1);
        assert_eq!(dir.live_devices(BOB).len(), 2);
        assert!(dir.revision() > before);
        dir.acknowledge(BOB);
        assert_eq!(dir.unseen(BOB), 0);

        // Invalid keys never get in.
        let mut forged = Identity::generate().public(BOB);
        forged.signature = two.public(BOB).signature;
        dir.update(BOB, vec![one.public(BOB), two.public(BOB), forged], 4);
        assert_eq!(dir.live_devices(BOB).len(), 2);

        // A device that goes is not sent to, but its key still checks old messages.
        let gone = two.device_id().to_owned();
        dir.update(BOB, vec![one.public(BOB)], 5);
        assert_eq!(dir.live_devices(BOB).len(), 1);
        assert!(dir.device(BOB, &gone).is_some());
        // Coming back with the same key is the same device: used again, and no news.
        dir.update(BOB, vec![one.public(BOB), two.public(BOB)], 6);
        assert_eq!(dir.live_devices(BOB).len(), 2);
        assert_eq!(dir.unseen(BOB), 0);
    }

    #[test]
    fn the_directory_remembers_across_runs() {
        let dir = std::env::temp_dir().join(format!("hermes-e2ee-{}", std::process::id()));
        let path = dir.join("known.json");
        let _ = std::fs::remove_file(&path);
        let (one, two) = (Identity::generate(), Identity::generate());
        let mut known = Directory::load(Some(path.clone()));
        known.update(BOB, vec![one.public(BOB)], 1);
        known.flush();
        // A server that swaps someone's keys while I am away is still noticed.
        let mut known = Directory::load(Some(path));
        known.update(BOB, vec![two.public(BOB)], 2);
        assert_eq!(known.unseen(BOB), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_newest_directory_is_what_gets_saved() {
        let dir = std::env::temp_dir().join(format!("hermes-e2ee-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("known.json");
        let mut known = Directory::load(Some(path.clone()));
        let one = Identity::generate();
        known.update(BOB, vec![one.public(BOB)], 1);
        known.flush();
        let saved = std::fs::read(&path).unwrap();
        // A crash in the middle of an earlier write left its temporary file behind.
        std::fs::write(dir.join("known.json.1-0.tmp"), b"{\"half").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), saved);

        // Many changes in a row, while earlier ones may still be on their way to the disk.
        let mut users = Vec::new();
        for i in 0..50 {
            let user = Id(1000 + i);
            known.update(user, vec![Identity::generate().public(user)], 2);
            users.push(user);
        }
        let devices = Identity::generate().public(BOB);
        known.update(BOB, vec![one.public(BOB), devices], 3);
        known.flush();
        let known = Directory::load(Some(path.clone()));
        assert_eq!(known.unseen(BOB), 1, "the last change won");
        assert!(users.iter().all(|u| known.live_devices(*u).len() == 1));
        drop(known);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unreadable_directory_is_kept_aside() {
        let dir = std::env::temp_dir().join(format!("hermes-e2ee-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("known.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let mut known = Directory::load(Some(path.clone()));
        assert!(known.damaged());
        assert_eq!(known.live_devices(BOB).len(), 0);
        known.update(BOB, vec![Identity::generate().public(BOB)], 1);
        known.flush();
        assert_eq!(
            std::fs::read(dir.join("known.damaged")).unwrap(),
            b"{ not json"
        );
        assert_eq!(
            Directory::load(Some(path)).live_devices(BOB).len(),
            1,
            "new keys are pinned in a new file"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn safety_numbers_agree_and_change_with_the_keys() {
        let (a, b, c) = (
            Identity::generate(),
            Identity::generate(),
            Identity::generate(),
        );
        let mine = safety_number(&[(ALICE, vec![a.public(ALICE)]), (BOB, vec![b.public(BOB)])]);
        let theirs = safety_number(&[(BOB, vec![b.public(BOB)]), (ALICE, vec![a.public(ALICE)])]);
        assert_eq!(mine, theirs);
        assert_eq!(mine.len(), 6 * 5 + 5);
        let swapped = safety_number(&[(ALICE, vec![a.public(ALICE)]), (BOB, vec![c.public(BOB)])]);
        assert_ne!(mine, swapped);
    }

    /// Two participants with each other's keys. `b` is participant 7 on `a`, and the reverse is 3.
    fn keyed_pair() -> (VoiceCrypto, VoiceCrypto) {
        let (alice, bob) = (Identity::generate(), Identity::generate());
        let mut a = VoiceCrypto::default();
        let mut b = VoiceCrypto::default();
        let (generation, seed) = a.new_key();
        let sealed = seal_voice_key(
            &alice,
            CHANNEL,
            ALICE,
            BOB,
            &[bob.public(BOB)],
            generation,
            &seed,
        )
        .unwrap();
        let opened =
            open_voice_key(&bob, CHANNEL, ALICE, BOB, &alice.public(ALICE), &sealed).unwrap();
        assert_eq!(*opened, *seed);
        a.use_key(generation, &seed);
        b.add_received(3, sealed.generation, &opened);
        (a, b)
    }

    fn voice(sequence: u16, opus: &[u8]) -> Vec<u8> {
        AudioHeader {
            voice_active: true,
            sender_id: 0,
            timestamp: u32::from(sequence) * 960,
            sequence,
            audio_level: 12,
        }
        .encode(opus)
    }

    #[test]
    fn voice_keys_are_for_one_person_in_one_room() {
        let (alice, bob, eve) = (
            Identity::generate(),
            Identity::generate(),
            Identity::generate(),
        );
        let sender = alice.public(ALICE);
        let seed = [7u8; 32];
        let sealed =
            seal_voice_key(&alice, CHANNEL, ALICE, BOB, &[bob.public(BOB)], 1, &seed).unwrap();
        assert!(open_voice_key(&bob, CHANNEL, ALICE, BOB, &sender, &sealed).is_ok());
        assert_eq!(
            open_voice_key(&bob, Id(5), ALICE, BOB, &sender, &sealed).err(),
            Some(E2eeError::Tampered),
            "replayed into another room"
        );
        assert_eq!(
            open_voice_key(&eve, CHANNEL, ALICE, BOB, &sender, &sealed).err(),
            Some(E2eeError::NotForThisDevice)
        );
    }

    #[test]
    fn voice_goes_through_sealed_and_comes_out_as_it_went_in() {
        let (mut a, b) = keyed_pair();
        let plain = voice(5, b"opus bytes");
        let mut wire = a.seal_audio(&plain).unwrap();
        assert!(!wire.windows(10).any(|w| w == b"opus bytes"));
        // The server only learns timing: not how loud, not whether it is voice.
        let (_, clear, _) = AudioHeader::decode_any(&wire).unwrap();
        assert_eq!(clear.audio_level, hermes_proto::voice::LEVEL_SILENT);
        // It fills in the sender.
        set_sender_id(&mut wire, 3);
        let (kind, sender, opened) = b.open_audio(&wire).unwrap();
        assert_eq!((kind, sender), (AudioKind::Voice, 3));
        let (header, opus) = AudioHeader::decode(&opened).unwrap();
        assert_eq!(opus, b"opus bytes");
        assert_eq!(header.audio_level, 12);
        assert_eq!(header.sender_id, 3);
    }

    #[test]
    fn voice_cannot_be_changed_or_played_without_the_key() {
        let (mut a, b) = keyed_pair();
        let mut wire = a.seal_audio(&voice(1, b"opus")).unwrap();
        set_sender_id(&mut wire, 3);
        assert!(b.open_audio(&wire).is_some());
        // Someone else's sender ID: another key, or none.
        let mut other = wire.clone();
        set_sender_id(&mut other, 4);
        assert!(b.open_audio(&other).is_none());
        // Changing the clear header or the data.
        let mut bad = wire.clone();
        bad[9] ^= 1;
        assert!(b.open_audio(&bad).is_none());
        let mut bad = wire.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(b.open_audio(&bad).is_none());
        // A plain frame in the same format.
        let mut plain = voice(1, b"not encrypted at all");
        set_sender_id(&mut plain, 3);
        assert!(b.open_audio(&plain).is_none());
        // Nothing goes out without a key.
        assert!(VoiceCrypto::default().seal_audio(&voice(1, b"x")).is_none());
        // And a newcomer without my key hears nothing.
        assert!(VoiceCrypto::default().open_audio(&wire).is_none());
    }

    #[test]
    fn nonces_never_repeat_even_if_the_audio_engine_starts_over() {
        let (mut a, _) = keyed_pair();
        // The same packet twice, as after reopening the microphone: its counters start again.
        let one = a.seal_audio(&voice(1, b"same")).unwrap();
        let two = a.seal_audio(&voice(1, b"same")).unwrap();
        assert_ne!(one, two);
        assert_ne!(
            one[HEADER_LEN..HEADER_LEN + SEAL_PREFIX],
            two[HEADER_LEN..HEADER_LEN + SEAL_PREFIX]
        );
    }

    #[test]
    fn a_new_key_shuts_out_who_only_had_the_old_one() {
        let (mut a, b) = keyed_pair();
        let (generation, seed) = a.new_key();
        a.use_key(generation, &seed);
        let mut wire = a.seal_audio(&voice(1, b"opus")).unwrap();
        set_sender_id(&mut wire, 3);
        assert!(b.open_audio(&wire).is_none(), "b was not given the new key");
    }

    #[test]
    fn old_keys_keep_working_for_a_moment_then_go() {
        let mut b = VoiceCrypto::default();
        let mut a = VoiceCrypto::default();
        let (g0, s0) = a.new_key();
        a.use_key(g0, &s0);
        b.add_received(3, g0, &s0);
        let mut wire = a.seal_audio(&voice(1, b"opus")).unwrap();
        set_sender_id(&mut wire, 3);
        for _ in 0..2 {
            let (g, s) = a.new_key();
            b.add_received(3, g, &s);
        }
        assert!(b.open_audio(&wire).is_some(), "two rotations later");
        for _ in 0..3 {
            let (g, s) = a.new_key();
            b.add_received(3, g, &s);
        }
        assert!(b.open_audio(&wire).is_none(), "long gone");
    }

    /// The server gives the lowest free participant number, and every start of the app counts its
    /// keys from 0: whoever comes back can have the same of both.
    #[test]
    fn who_joins_again_is_heard_at_once() {
        let mut b = VoiceCrypto::default();
        let talk = |b: &VoiceCrypto, a: &mut VoiceCrypto, packets: u16| {
            (0..packets)
                .filter(|n| {
                    let mut wire = a.seal_audio(&voice(*n, b"opus")).unwrap();
                    set_sender_id(&mut wire, 3);
                    b.open_audio(&wire).is_some()
                })
                .count()
        };
        let mut before = VoiceCrypto::default();
        let (g, first) = before.new_key();
        before.use_key(g, &first);
        b.add_received(3, g, &first);
        let mut recorded = before.seal_audio(&voice(0, b"opus")).unwrap();
        set_sender_id(&mut recorded, 3);
        assert!(b.open_audio(&recorded).is_some());
        assert_eq!(talk(&b, &mut before, 500), 500);
        b.remove_participant(3);
        let mut after = VoiceCrypto::default();
        let (again, seed) = after.new_key();
        assert_eq!(again, g);
        after.use_key(again, &seed);
        b.add_received(3, again, &seed);
        assert_eq!(
            talk(&b, &mut after, 50),
            50,
            "heard from the first packet on"
        );
        // A server that sends the old key and a recorded packet again gets nothing played.
        b.reset();
        b.add_received(3, g, &first);
        assert!(b.open_audio(&recorded).is_none());
    }

    #[test]
    fn padding_hides_small_differences_in_size() {
        let (mut a, _) = keyed_pair();
        let one = a.seal_audio(&voice(1, &[0; 40])).unwrap();
        let two = a.seal_audio(&voice(2, &[0; 50])).unwrap();
        assert_eq!(one.len(), two.len());
    }

    #[test]
    fn a_frame_at_the_largest_size_still_fits() {
        let (mut a, b) = keyed_pair();
        let room = MAX_DATAGRAM - HEADER_LEN - SEAL_PREFIX - TAG_LEN - 4;
        let mut wire = a.seal_audio(&voice(1, &vec![1; room])).unwrap();
        assert!(wire.len() <= MAX_DATAGRAM);
        set_sender_id(&mut wire, 3);
        assert!(b.open_audio(&wire).is_some());
    }

    #[test]
    fn video_frames_are_sealed_with_the_header_in_clear() {
        let (mut a, b) = keyed_pair();
        let header = hermes_proto::voice::VideoHeader {
            keyframe: true,
            sender_id: 0,
            width: 1920,
            height: 1080,
            timestamp: 40,
            ..Default::default()
        }
        .encode();
        let mut wire = a.seal_video(&header, b"h264 frame").unwrap();
        assert!(!wire.windows(10).any(|w| w == b"h264 frame"));
        assert!(
            hermes_proto::voice::VideoHeader::decode(&wire)
                .unwrap()
                .keyframe
        );
        set_video_sender_id(&mut wire, 3);
        let on_wire: [u8; VIDEO_HEADER_LEN] = wire[..VIDEO_HEADER_LEN].try_into().unwrap();
        assert_eq!(
            b.open_video(3, &on_wire, &wire[VIDEO_HEADER_LEN..])
                .unwrap(),
            b"h264 frame"
        );
        // A keyframe flag flipped by the server is noticed.
        let mut flipped = on_wire;
        flipped[1] = 0;
        assert!(
            b.open_video(3, &flipped, &wire[VIDEO_HEADER_LEN..])
                .is_none()
        );
    }

    #[test]
    fn a_camera_has_its_own_key_and_cannot_pass_for_a_screen() {
        use hermes_proto::voice::{VideoHeader, VideoSource};
        let (mut a, b) = keyed_pair();
        let header = |source| {
            VideoHeader {
                source,
                keyframe: true,
                width: 640,
                height: 360,
                ..Default::default()
            }
            .encode()
        };
        let (screen, camera) = (header(VideoSource::Screen), header(VideoSource::Camera));
        let sealed = a.seal_video(&camera, b"a face").unwrap();
        let body = &sealed[VIDEO_HEADER_LEN..];
        // Both streams count from zero: the same number under another key is no repeat.
        let share = a.seal_video(&screen, b"a desk").unwrap();
        assert_eq!(
            body[..SEAL_PREFIX],
            share[VIDEO_HEADER_LEN..][..SEAL_PREFIX]
        );
        assert!(b.open_video(3, &screen, body).is_none());
        assert_eq!(b.open_video(3, &camera, body).unwrap(), b"a face");
        assert!(b.open_video(3, &camera, body).is_none(), "a repeat");
        assert_eq!(
            b.open_video(3, &screen, &share[VIDEO_HEADER_LEN..])
                .unwrap(),
            b"a desk"
        );
    }

    fn hello() -> Inner {
        Inner {
            content: "hello".into(),
            ..Inner::default()
        }
    }

    #[test]
    fn a_channel_message_opens_only_with_its_key_channel_and_author() {
        let alice = Identity::generate();
        let sender = alice.public(ALICE);
        let key = new_channel_key();
        let env = seal_channel_message(&alice, ALICE, CHANNEL, 3, &key, &hello()).unwrap();
        assert_eq!(env.epoch, Some(3));
        let (inner, _) = open_channel_message(ALICE, CHANNEL, &sender, &env, &key).unwrap();
        assert_eq!(inner, hello());

        let other = new_channel_key();
        assert_eq!(
            open_channel_message(ALICE, CHANNEL, &sender, &env, &other).unwrap_err(),
            E2eeError::Tampered
        );
        assert_eq!(
            open_channel_message(ALICE, Id(101), &sender, &env, &key).unwrap_err(),
            E2eeError::Tampered
        );
        assert_eq!(
            open_channel_message(EVE, CHANNEL, &sender, &env, &key).unwrap_err(),
            E2eeError::Tampered
        );
        // Claiming another key number breaks the signature.
        let mut moved = env.clone();
        moved.epoch = Some(4);
        assert_eq!(
            open_channel_message(ALICE, CHANNEL, &sender, &moved, &key).unwrap_err(),
            E2eeError::Tampered
        );
    }

    #[test]
    fn a_channel_key_opens_only_for_its_device_and_with_its_signature() {
        let (alice, bob, eve) = (
            Identity::generate(),
            Identity::generate(),
            Identity::generate(),
        );
        let sender = alice.public(ALICE);
        let key = new_channel_key();
        let sealed =
            seal_channel_key(&alice, ALICE, CHANNEL, 1, &key, BOB, &bob.public(BOB)).unwrap();
        assert_eq!(
            *open_channel_key(&bob, CHANNEL, &sealed, &sender).unwrap(),
            *key
        );
        assert!(open_channel_key(&eve, CHANNEL, &sealed, &sender).is_err());
        assert_eq!(
            open_channel_key(&bob, Id(101), &sealed, &sender).unwrap_err(),
            E2eeError::Tampered
        );
        let mut older = sealed.clone();
        older.epoch = 2;
        assert_eq!(
            open_channel_key(&bob, CHANNEL, &older, &sender).unwrap_err(),
            E2eeError::Tampered
        );
    }

    #[test]
    fn a_handover_is_proven_with_the_key_and_a_wrong_key_contradicts_its_check() {
        let (maker, other) = (Identity::generate(), Identity::generate());
        let key = new_channel_key();
        let to = other.public(Id(2));
        let sealed = seal_channel_key(&maker, Id(1), Id(9), 3, &key, Id(2), &to).unwrap();
        assert!(proves_handover(&key, Id(9), &sealed));
        assert!(!proves_handover(&new_channel_key(), Id(9), &sealed));
        assert!(!proves_handover(&key, Id(8), &sealed));
        // Moved to another device, as a server would to let one of its own in.
        let mut moved = sealed.clone();
        moved.device = Identity::generate().device_id().to_owned();
        assert!(!proves_handover(&key, Id(9), &moved));

        let check = epoch_check(&maker, Id(1), Id(9), 3, &key);
        let by = maker.public(Id(1));
        assert!(!contradicts_check(&key, Id(9), &check, &by));
        assert!(contradicts_check(&new_channel_key(), Id(9), &check, &by));
        // A check someone else signed says nothing.
        let mut forged = epoch_check(&other, Id(1), Id(9), 3, &new_channel_key());
        forged.device = check.device.clone();
        assert!(!contradicts_check(&key, Id(9), &forged, &by));
    }

    #[test]
    fn a_reaction_seals_the_same_way_every_time_and_only_for_its_message() {
        let key = encode_key(&new_channel_key());
        let other = encode_key(&new_channel_key());
        let token = seal_reaction(&key, "\u{1F44D}").unwrap();
        assert_eq!(token, seal_reaction(&key, "\u{1F44D}").unwrap());
        assert_ne!(token, seal_reaction(&other, "\u{1F44D}").unwrap());
        assert_eq!(
            token.len(),
            seal_reaction(&key, "\u{1F469}\u{200D}\u{1F4BB}")
                .unwrap()
                .len(),
            "the length says nothing of which emoji it is"
        );
        assert_eq!(open_reaction(&key, &token).as_deref(), Some("\u{1F44D}"));
        assert_eq!(open_reaction(&other, &token), None);
        assert_eq!(open_reaction(&key, "\u{1F44D}"), None);
        // The longest a server's own emoji can be.
        let own = hermes_proto::models::CustomEmoji {
            id: Id(i64::MAX as u64),
            name: "n".repeat(hermes_proto::markup::EMOJI_NAME_MAX),
        };
        let sealed = seal_reaction(&key, &own.token()).unwrap();
        assert_eq!(sealed.len(), token.len());
        assert_eq!(open_reaction(&key, &sealed), Some(own.token()));
    }

    #[test]
    fn what_is_kept_on_this_device_opens_only_with_its_key() {
        let key = new_channel_key();
        let sealed = seal_local(&key, b"keys").unwrap();
        assert_eq!(open_local(&key, &sealed).unwrap().as_slice(), b"keys");
        assert!(open_local(&new_channel_key(), &sealed).is_err());
        assert!(open_local(&key, &sealed[..10]).is_err());
    }
}

#[cfg(test)]
mod trust_tests {
    use super::*;

    fn device() -> DeviceKeys {
        Identity::generate().public(Id(1))
    }

    #[test]
    fn a_device_that_comes_back_is_no_news_and_signs_nothing_while_gone() {
        let mut directory = Directory::load(None);
        let (a, b) = (device(), device());
        directory.update(Id(1), vec![a.clone(), b.clone()], 0);
        assert_eq!(directory.unseen(Id(1)), 0);
        directory.update(Id(1), vec![a.clone()], 10);
        assert!(directory.revoked_before(Id(1), &b.device_id, 20));
        assert!(!directory.revoked_before(Id(1), &b.device_id, 5));
        // Back with the same key: the same device signed in again.
        directory.update(Id(1), vec![a, b.clone()], 30);
        assert_eq!(directory.unseen(Id(1)), 0);
        assert!(!directory.revoked_before(Id(1), &b.device_id, 40));
    }

    #[test]
    fn a_known_device_can_stand_for_an_account_key() {
        let (user, other) = (Id(1), Id(2));
        let (known, stranger) = (Identity::generate(), Identity::generate());
        let start = || {
            let mut directory = Directory::load(None);
            directory.update(user, vec![known.public(user)], 0);
            directory
        };
        let account = Identity::generate().public(user);
        let vouched = |vouch| DeviceKeys {
            vouch: Some(vouch),
            ..account.clone()
        };
        let good = vouched(known.vouch(user, &account.device_id));
        let mut directory = start();
        directory.update(user, vec![known.public(user), good.clone()], 1);
        assert_eq!(directory.unseen(user), 0);

        let gone = DeviceKeys {
            revoked: true,
            ..known.public(user)
        };
        for (why, devices) in [
            ("no word", vec![known.public(user), account.clone()]),
            (
                "from a device that is new itself",
                vec![
                    known.public(user),
                    stranger.public(user),
                    vouched(stranger.vouch(user, &account.device_id)),
                ],
            ),
            (
                "about another device",
                vec![known.public(user), vouched(known.vouch(user, "abcd"))],
            ),
            (
                "about another person",
                vec![
                    known.public(user),
                    vouched(known.vouch(other, &account.device_id)),
                ],
            ),
            ("from one that is signed out", vec![gone, good]),
        ] {
            let mut directory = start();
            directory.update(user, devices, 1);
            assert!(directory.unseen(user) > 0, "{why}");
        }
    }

    #[test]
    fn a_damaged_file_is_set_aside_and_said() {
        let dir = std::env::temp_dir().join(format!("hermes-damaged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("known.json");
        std::fs::write(&path, b"not json").unwrap();
        assert!(Directory::load(Some(path.clone())).damaged());
        assert!(dir.join("known.damaged").exists());
        assert!(!Directory::load(Some(path)).damaged());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_packet_counts_once() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(10));
        assert!(!window.accept(10));
        assert!(window.accept(12));
        assert!(window.accept(11), "late but new");
        assert!(!window.accept(11));
        assert!(window.accept(1000));
        assert!(!window.accept(12), "too old to tell");
    }

    #[test]
    fn a_message_cannot_be_moved_or_rolled_back() {
        let at = |ms: u64| Id((ms - hermes_proto::id::HERMES_EPOCH_MS) << 22);
        let now = 1_800_000_000_000_u64;
        let id = at(now);
        let inner = |sent: u64, edits| Inner {
            sent_at: Some(sent as i64),
            edits,
            ..Inner::default()
        };
        assert!(!replayed(&inner(now, None), id, None));
        assert!(!replayed(&Inner::default(), id, None), "older clients");
        assert!(
            replayed(&inner(now - 86_400_000, None), id, None),
            "old as new"
        );
        let edited = Some(now as i64 + 5000);
        assert!(!replayed(&inner(now + 5000, Some(id)), id, edited));
        assert!(
            replayed(&inner(now + 5000, Some(Id(7))), id, edited),
            "another's edit"
        );
        assert!(
            replayed(&inner(now + 5000, Some(id)), id, None),
            "edit as new"
        );
        assert!(
            replayed(&inner(now, None), id, edited),
            "back to the original"
        );
    }
}
