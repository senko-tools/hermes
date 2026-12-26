//! End-to-end encryption on the wire (docs/e2ee.md): device keys, sealed messages and sealed voice
//! keys. Everything here is opaque to the server, which only stores and forwards it. Binary values
//! are base64 strings. No cryptography happens here; `hermes-client-core` does it.

use serde::{Deserialize, Serialize};

use crate::id::Id;

/// The version of the format below.
pub const VERSION: u8 = 1;
/// An [`Envelope`] whose key is sealed to the channel's [`Letterbox`]: written by a bot.
pub const LETTERBOX_VERSION: u8 = 2;
/// Largest [`Envelope`], serialized, that the server stores: a message at the longest length, with
/// room for the keys of a large group's devices.
pub const MAX_ENVELOPE_BYTES: usize = 256 * 1024;
/// Largest sealed voice key the server relays.
pub const MAX_VOICE_KEY_BYTES: usize = 16 * 1024;
/// Devices one account can have at once.
pub const MAX_DEVICES: usize = 32;
/// Users asked about in one `POST /users/devices`.
pub const MAX_DEVICE_QUERY: usize = 100;

/// A device's public keys. The private ones never leave the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceKeys {
    /// Hex of the first 16 bytes of the SHA-256 of `sign_key`, so it cannot be claimed for
    /// another key.
    pub device_id: String,
    /// Ed25519 public key: signs what the device sends.
    pub sign_key: String,
    /// X25519 public key: what is encrypted for the device.
    pub dh_key: String,
    /// `sign_key`'s signature over the user ID and `dh_key`.
    pub signature: String,
    /// No longer gets anything new, but its old messages can still be checked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revoked: bool,
    /// On the account's own key pair: the device that made it, or got it from the backup, says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vouch: Option<Vouch>,
}

/// One device's word that another key pair is the same person's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vouch {
    /// The device that signed.
    pub by: String,
    /// Over the user ID and the other device's ID.
    pub signature: String,
}

/// `PUT /users/@me/devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterDeviceRequest {
    pub device_id: String,
    pub sign_key: String,
    pub dh_key: String,
    pub signature: String,
    /// The key pair of the account itself, whose secret is in the key backup: it outlives every
    /// session, and takes the place of the one before it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vouch: Option<Vouch>,
}

/// `POST /users/devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceQuery {
    pub user_ids: Vec<Id>,
}

/// A user's devices, revoked ones included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDevices {
    pub user_id: Id,
    pub devices: Vec<DeviceKeys>,
}

/// A symmetric key sealed for one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedKey {
    pub device: String,
    pub key: String,
}

/// An encrypted message, as the server stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u8,
    /// The device that sealed and signed it.
    pub device: String,
    /// One-time X25519 public key the [`WrappedKey`]s are sealed with.
    pub eph: String,
    pub nonce: String,
    pub ciphertext: String,
    pub keys: Vec<WrappedKey>,
    /// `device`'s signature over all of the above, the channel and the author.
    pub sig: String,
    /// In a server channel: which of its keys the message's key is sealed under (in `keys`, as
    /// a single entry with no device). `None` in a DM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u32>,
}

/// The most sealed keys one request can carry.
pub const MAX_CHANNEL_KEYS: usize = 4096;
/// A sealed reaction's emoji starts with this, then hex, so it cannot be mistaken for an emoji.
pub const SEALED_REACTION_PREFIX: &str = "e2-";

/// Who hands a channel's keys to those who lack them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyHandover {
    /// Any member's client, by itself.
    Automatic,
    /// Someone with `MANAGE_SPACE`, by hand.
    Approved,
}

/// The rules of a server, or what they come to for a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyPolicy {
    pub handover: KeyHandover,
    /// Whether a new member gets the keys of what was written before.
    pub new_members_read_history: bool,
}

/// What a channel changes of its server's rules; `None` follows the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyPolicyOverride {
    #[serde(default)]
    pub handover: Option<KeyHandover>,
    #[serde(default)]
    pub new_members_read_history: Option<bool>,
}

/// Where a bot puts messages for a channel it cannot read: a public key made from the channel's
/// key, whose other half everyone who holds that key can make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Letterbox {
    pub epoch: u32,
    /// X25519 public key.
    pub key: String,
}

/// A letterbox and the member who says it is the channel's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedLetterbox {
    pub letterbox: Letterbox,
    pub user_id: Id,
    pub device: String,
    /// `device`'s signature over all of the above and the channel.
    pub sig: String,
}

/// A channel's key of one epoch, sealed by one device for one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedChannelKey {
    pub epoch: u32,
    /// Who it is for.
    pub user_id: Id,
    pub device: String,
    pub sender_id: Id,
    pub sender_device: String,
    pub eph: String,
    pub key: String,
    /// `sender_device`'s signature over all of the above and the channel.
    pub sig: String,
    /// Made with the channel key itself over who it is for: only someone who holds the key can
    /// have let this device in, whatever the server says. Older clients send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
}

/// What the maker of a channel's key said it is, without giving it away: a device handed another
/// key under the same number notices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochCheck {
    pub epoch: u32,
    /// Who started the epoch, and with which device.
    pub user_id: Id,
    pub device: String,
    /// A hash of the key, base64.
    pub hash: String,
    /// `device`'s signature over the hash, the epoch and the channel.
    pub sig: String,
}

/// `GET /channels/{id}/keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelKeysQuery {
    pub device: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelKeysResponse {
    /// 0 while the channel has no key yet.
    pub current_epoch: u32,
    /// Someone who holds the current key can no longer read the channel.
    pub rotate_needed: bool,
    pub policy: KeyPolicy,
    /// The keys sealed for the device that asked.
    pub keys: Vec<SealedChannelKey>,
    /// What those keys must be, for epochs whose maker said so.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<EpochCheck>,
    /// Someone who may approve turned this device's request down.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub declined: bool,
    /// There are bots here and nobody has said what the current key's letterbox is
    /// (`PUT /channels/{id}/letterbox`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wants_letterbox: bool,
}

/// `GET /channels/{id}/keys/members`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyMembers {
    /// Everyone who can read the channel.
    pub users: Vec<Id>,
    /// Those who hold its current key.
    pub holders: Vec<Id>,
    /// The current key as handed to each device: who was let in, for a client to check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handovers: Vec<SealedChannelKey>,
}

/// `POST /channels/{id}/keys/epochs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartEpochRequest {
    pub epoch: u32,
    pub keys: Vec<SealedChannelKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<EpochCheck>,
    /// The new key's letterbox, for the bots here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letterbox: Option<SignedLetterbox>,
}

/// `PUT /channels/{id}/keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverKeysRequest {
    pub keys: Vec<SealedChannelKey>,
}

/// `POST /channels/{id}/keys/requests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestKeysRequest {
    pub device: String,
    /// The epochs whose key the device has already, from wherever.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<u32>,
    /// Epochs whose key was handed over but is not the right one: someone else may replace it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<u32>,
    /// Asks once more after the request was turned down.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
}

/// `POST /channels/{id}/keys/requests/decline`: by someone who may approve. The device is told,
/// and its request no longer shows until it asks again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclineKeyRequest {
    pub user_id: Id,
    pub device: String,
}

/// `POST /users/@me/key-requests`: asks for every key a device lacks, in all channels that share
/// their past with new devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestAllKeysRequest {
    pub device: String,
    /// The keys it has already: a channel and its epochs.
    #[serde(default)]
    pub held: Vec<HeldKeys>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldKeys {
    pub channel_id: Id,
    pub epochs: Vec<u32>,
}

/// A device waiting for a channel's keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRequest {
    pub channel_id: Id,
    pub user_id: Id,
    pub device: String,
    /// The epochs whose key it has already: only the others are missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<u32>,
    /// When it first asked, Unix milliseconds; 0 if the server does not say.
    #[serde(default)]
    pub asked_at: i64,
}

impl KeyRequest {
    /// Whether both are the same device asking for the same channel, however far they got.
    pub fn same_device(&self, other: &KeyRequest) -> bool {
        self.channel_id == other.channel_id
            && self.user_id == other.user_id
            && self.device == other.device
    }
}

/// The longest key backup a server keeps, as base64 (docs/e2ee.md, "Recovery key").
pub const MAX_KEY_BACKUP_CHARS: usize = 1024 * 1024;

/// `GET /users/@me/key-backup`: this account's keys, sealed with its recovery key, which the
/// server never sees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBackup {
    /// Counts up with every upload.
    pub version: u32,
    /// The sealed keys, base64.
    pub data: String,
    /// Unix ms.
    pub updated_at: i64,
    /// Missing: `data` is sealed with the recovery key itself (from before easy sign-in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locks: Option<KeyLocks>,
}

/// The key a backup is sealed with, locked once for each way to open it. Base64.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyLocks {
    /// Opens with the secret made from the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Opens with the recovery key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
    /// Said by the server: the password was changed without renewing its lock, so a device that
    /// has the key should.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relock: bool,
}

/// Longest lock, base64.
pub const MAX_KEY_LOCK_CHARS: usize = 256;

/// The HKDF info of the two secrets made from a password (docs/e2ee.md, "Easy sign-in").
pub const SIGN_IN_SECRET_INFO: &[u8] = b"hermes-account/v1/sign-in";
pub const UNLOCK_SECRET_INFO: &[u8] = b"hermes-account/v1/unlock";

/// `PUT /users/@me/key-backup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutKeyBackup {
    pub data: String,
    /// The version this one was made from (0: there was none). The server refuses it with
    /// `CONFLICT` when another device was quicker, or when it is missing and a backup exists, so
    /// no device replaces keys it has not seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version: Option<u32>,
    /// Missing: the locks there are stay, because `data` is sealed with the same key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locks: Option<KeyLocks>,
}

/// The longest sealed keys a device link carries, as base64.
pub const MAX_KEY_LINK_CHARS: usize = MAX_KEY_BACKUP_CHARS;
/// How long a device link waits, in ms.
pub const KEY_LINK_TTL_MS: i64 = 5 * 60 * 1000;

/// A new device asking my other devices for my keys (docs/e2ee.md, "Linking a device"). The
/// server relays it between one account's own sessions; each step is set once, in order:
/// `commit` (new device), `answer` (a device that has the keys), `reveal` (new device), `data`
/// (the answering device, after the person compared the number both show).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyLink {
    pub id: Id,
    /// The asking device.
    pub device: String,
    /// SHA-256 of the asking device's one-time public key, base64: it is chosen before it sees
    /// the answer, so nobody in between can pick keys that make the numbers match.
    pub commit: String,
    /// The answering device and its one-time public key.
    #[serde(default)]
    pub answer_device: Option<String>,
    #[serde(default)]
    pub answer: Option<String>,
    /// The asking device's one-time public key.
    #[serde(default)]
    pub reveal: Option<String>,
    /// The keys, sealed for the two one-time keys.
    #[serde(default)]
    pub data: Option<String>,
    /// Unix ms.
    pub created_at: i64,
}

/// `POST /users/@me/key-links`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartKeyLink {
    pub device: String,
    pub commit: String,
}

/// `PATCH /users/@me/key-links/{id}`: the next step of a link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum KeyLinkStep {
    Answer { device: String, key: String },
    Reveal { key: String },
    Data { data: String },
}

/// A voice participant's sender key, sealed for the devices of one other participant. Relayed by
/// the server as a string, as JSON, in `voice_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceKey {
    pub v: u8,
    /// Which of the sender's keys this is; datagrams name it.
    pub generation: u8,
    pub device: String,
    pub eph: String,
    pub keys: Vec<WrappedKey>,
    /// `device`'s signature over all of the above, the channel, the sender and the recipient.
    pub sig: String,
}

/// How an opened message stands. Not on the wire: the client fills it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MessageLock {
    /// Not encrypted: everything in a space, and DMs from before encryption.
    #[default]
    Plain,
    /// Decrypted and its signature checked.
    Sealed,
    /// Encrypted, but not for this device (sent before it existed).
    NotForThisDevice,
    /// Encrypted, and the signature or the data is wrong.
    Tampered,
    /// In clear where everything is encrypted: not something its author can be shown to have
    /// written.
    Unsealed,
}

/// The key of an encrypted attachment, from inside its message. Not on the wire as such: the client
/// keeps it with the attachment to decrypt the download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedFile {
    pub key: String,
    pub nonce: String,
    /// The name the file is stored under on the server.
    pub stored_name: String,
    /// What was done to the file before it was encrypted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<Compression>,
    /// A small preview of a picture, encrypted and stored beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<SealedThumb>,
    /// Sealed in pieces of this many bytes, each on its own, so a part of the file can be read
    /// without the rest (media starts while it downloads). `None`: sealed as one block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_size: Option<u32>,
    /// Covered until it is clicked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spoiler: bool,
    /// What the sender says it shows, for those who can't see it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

/// Where a picture's encrypted preview is, and its key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedThumb {
    pub id: Id,
    pub key: String,
    pub nonce: String,
    pub stored_name: String,
}

/// How a file was made smaller before it was encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compression {
    Zstd,
}
