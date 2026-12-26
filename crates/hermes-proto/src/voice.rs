//! Voice protocol (PLAN.md section 12): the QUIC control stream messages and their framing, the
//! audio datagram format and the screen share frame format. No I/O.

use serde::{Deserialize, Serialize};

use crate::id::Id;

/// ALPN of the voice QUIC endpoint.
pub const ALPN: &[u8] = b"hermes-voice/1";

/// Join tokens are valid this long (and single-use).
pub const TOKEN_LIFETIME_SECS: u64 = 30;

/// QUIC idle timeout and keep-alive interval (PLAN.md 12.2).
pub const IDLE_TIMEOUT_MS: u64 = 15_000;
pub const KEEP_ALIVE_MS: u64 = 5_000;

// ---------------------------------------------------------------------------------------------
// Control stream
// ---------------------------------------------------------------------------------------------

/// Largest control frame body either side accepts.
pub const MAX_CONTROL_FRAME: usize = 64 * 1024;

/// Client → server messages on the control stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "d", rename_all = "snake_case")]
pub enum ClientControl {
    /// First message on the stream.
    Auth {
        token: String,
        self_mute: bool,
        self_deaf: bool,
        /// Screen share codecs this client decodes besides H.264 (which every client does).
        /// Older clients leave it out: they get H.264 only.
        #[serde(
            default,
            deserialize_with = "crate::compat::lenient_vec",
            skip_serializing_if = "Vec::is_empty"
        )]
        decodes: Vec<VideoCodec>,
    },
    /// Move this connection to another room (after `/voice/join` or a `moved`).
    Switch {
        token: String,
    },
    SetState {
        self_mute: bool,
        self_deaf: bool,
    },
    /// `t` is echoed back in `pong`.
    Ping {
        t: u64,
    },
    Leave {},
    /// I start sharing my screen (`STREAM`); frames follow on unidirectional streams.
    ShareStart {
        /// I can send a low layer too ([`VideoLayer::Low`]), while someone watches it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        low_layer: bool,
        /// Codecs I can encode the full layer in besides H.264.
        #[serde(
            default,
            deserialize_with = "crate::compat::lenient_vec",
            skip_serializing_if = "Vec::is_empty"
        )]
        encodes: Vec<VideoCodec>,
    },
    ShareStop {},
    /// Start (or stop) receiving someone's screen share; again with another `layer` to switch
    /// layers (the server keeps the full one if the sharer sends no low one).
    Watch {
        participant_id: u16,
        watching: bool,
        #[serde(default, skip_serializing_if = "VideoLayer::is_high")]
        layer: VideoLayer,
    },
    /// Ask a sharer for a keyframe (a frame was lost or the picture is broken).
    RequestKeyframe {
        participant_id: u16,
    },
    /// I turn my camera on (`STREAM`), beside a screen share or without one. These four only go to
    /// a server that said `cameras` in `ready`; they work like their screen share counterparts.
    CameraStart {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        low_layer: bool,
    },
    CameraStop {},
    WatchCamera {
        participant_id: u16,
        watching: bool,
        #[serde(default, skip_serializing_if = "VideoLayer::is_high")]
        layer: VideoLayer,
    },
    RequestCameraKeyframe {
        participant_id: u16,
    },
    /// My sender key, sealed for participant `to` (a [`crate::e2ee::VoiceKey`] as JSON).
    VoiceKey {
        to: u16,
        key: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub participant_id: u16,
    pub user_id: Id,
}

/// Server → client messages on the control stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "d", rename_all = "snake_case")]
pub enum ServerControl {
    /// Answer to `auth` and `switch`. `participants` are the others already in the room.
    Ready {
        participant_id: u16,
        room_id: Id,
        bitrate: u32,
        participants: Vec<Participant>,
        /// Those of `participants` sharing their screen.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sharing: Vec<u16>,
        /// The server forwards share audio datagrams ([`PACKET_TYPE_SHARE_AUDIO`]) to watchers.
        /// Older servers leave it out and drop them.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        share_audio: bool,
        /// The server forwards cameras ([`PACKET_TYPE_CAMERA`]). Older servers leave it out.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cameras: bool,
        /// Those of `participants` whose camera is on.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        filming: Vec<u16>,
    },
    ParticipantJoined(Participant),
    ParticipantLeft {
        participant_id: u16,
    },
    ServerState {
        server_mute: bool,
        server_deaf: bool,
    },
    BitrateChanged {
        bitrate: u32,
    },
    /// A moderator moved you; `switch` with this token.
    Moved {
        token: String,
    },
    /// You are no longer in a room. The connection stays usable for a later `switch`.
    Kicked {
        reason: KickReason,
    },
    Pong {
        t: u64,
    },
    Error {
        code: String,
        message: String,
    },
    ShareStarted {
        participant_id: u16,
    },
    ShareStopped {
        participant_id: u16,
    },
    /// Someone started watching your share or lost a frame: send a keyframe of `layer` next,
    /// or with `recovery` a recovery frame (everyone who lost frames still has the last
    /// reference frame); an encoder without long-term references sends a keyframe instead.
    KeyframeRequested {
        #[serde(default, skip_serializing_if = "VideoLayer::is_high")]
        layer: VideoLayer,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recovery: bool,
    },
    /// How many members watch your share: sent after `share_start` and whenever it changes.
    /// While it is 0, frames go nowhere, so a sharer may stop capturing and encoding.
    ShareWatchers {
        count: u16,
        /// How many of them watch the low layer. Older servers leave it out (they know no
        /// layers: send the full one only, and step down when keyframes are asked for often).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        low: Option<u16>,
        /// The codec for the full layer: the best that every one of its watchers decodes.
        #[serde(default, skip_serializing_if = "VideoCodec::is_h264")]
        codec: VideoCodec,
    },
    /// The camera counterparts of `share_started`, `share_stopped`, `keyframe_requested` and
    /// `share_watchers`. Clients that don't know cameras skip them.
    CameraStarted {
        participant_id: u16,
    },
    CameraStopped {
        participant_id: u16,
    },
    CameraKeyframeRequested {
        #[serde(default, skip_serializing_if = "VideoLayer::is_high")]
        layer: VideoLayer,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recovery: bool,
    },
    CameraWatchers {
        count: u16,
        #[serde(default)]
        low: u16,
    },
    /// Someone's sender key, sealed for you (a [`crate::e2ee::VoiceKey`] as JSON).
    VoiceKey {
        from: u16,
        key: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KickReason {
    /// The same user joined voice from another connection.
    JoinedElsewhere,
    /// The channel was deleted.
    ChannelDeleted,
    /// You can no longer see or connect to the channel (left or removed from the space).
    Removed,
    /// A moderator disconnected you. Also any reason from a newer server.
    #[serde(other)]
    Disconnected,
}

/// `u32` big-endian length prefix + JSON body.
pub fn encode_frame<T: Serialize>(msg: &T) -> Vec<u8> {
    let body = serde_json::to_vec(msg).expect("control messages always serialize");
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&u32::try_from(body.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// Reads a frame's length prefix; `None` if it exceeds [`MAX_CONTROL_FRAME`].
pub fn frame_len(prefix: [u8; 4]) -> Option<usize> {
    let len = u32::from_be_bytes(prefix) as usize;
    (len <= MAX_CONTROL_FRAME).then_some(len)
}

// ---------------------------------------------------------------------------------------------
// Audio datagrams (PLAN.md 12.4)
// ---------------------------------------------------------------------------------------------

/// 2: the payload is end-to-end encrypted (docs/e2ee.md). Clients and servers from before that
/// drop these, and these clients drop what those send, so nothing is ever played or sent in clear.
pub const PACKET_VERSION: u8 = 2;
pub const PACKET_TYPE_AUDIO: u8 = 1;
/// The sound of a screen share: the same header as [`PACKET_TYPE_AUDIO`], stereo Opus, sent
/// only to the share's watchers. Its `timestamp` counts 48 kHz samples since the share started,
/// on the same clock as the share's video timestamps (milliseconds), so the two can be played in
/// sync. Clients and servers that predate it drop it (unknown type).
pub const PACKET_TYPE_SHARE_AUDIO: u8 = 3;
/// Share audio datagrams a sharer may send per second on average (50 at 20 ms, plus slack);
/// the server drops the rest.
pub const MAX_SHARE_AUDIO_RATE: u32 = 60;
/// How many share audio datagrams may arrive ahead of [`MAX_SHARE_AUDIO_RATE`].
pub const SHARE_AUDIO_BURST: u32 = 10;
pub const HEADER_LEN: usize = 11;
/// Datagrams larger than this are dropped by the server.
pub const MAX_DATAGRAM: usize = 1000;
/// 20 ms at 48 kHz.
pub const FRAME_SAMPLES: u32 = 960;
/// `audio_level` of silence.
pub const LEVEL_SILENT: u8 = 127;

const FLAG_VOICE_ACTIVE: u8 = 1;

/// The fixed header of an audio datagram; the Opus frame follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioHeader {
    pub voice_active: bool,
    /// The sender's participant ID. The server overwrites it.
    pub sender_id: u16,
    /// In 48 kHz samples; +960 per 20 ms frame.
    pub timestamp: u32,
    /// +1 per packet, wraps.
    pub sequence: u16,
    /// 0 = loud … 127 = silent (-dBov, as in RFC 6464).
    pub audio_level: u8,
}

/// Which stream an audio datagram belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioKind {
    /// The microphone ([`PACKET_TYPE_AUDIO`]).
    Voice,
    /// A screen share's sound ([`PACKET_TYPE_SHARE_AUDIO`]).
    Share,
}

impl AudioKind {
    fn packet_type(self) -> u8 {
        match self {
            AudioKind::Voice => PACKET_TYPE_AUDIO,
            AudioKind::Share => PACKET_TYPE_SHARE_AUDIO,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketError {
    TooShort,
    TooLarge,
    BadVersion(u8),
    UnknownType(u8),
    /// A video frame in a codec this version does not know.
    UnknownCodec(u8),
}

impl AudioHeader {
    /// Writes the header and `opus` into one voice datagram.
    pub fn encode(&self, opus: &[u8]) -> Vec<u8> {
        self.encode_as(AudioKind::Voice, opus)
    }

    /// Writes the header and `opus` into one datagram of `kind`.
    pub fn encode_as(&self, kind: AudioKind, opus: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + opus.len());
        out.push((PACKET_VERSION << 4) | kind.packet_type());
        out.push(if self.voice_active {
            FLAG_VOICE_ACTIVE
        } else {
            0
        });
        out.extend_from_slice(&self.sender_id.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.sequence.to_be_bytes());
        out.push(self.audio_level.min(LEVEL_SILENT));
        out.extend_from_slice(opus);
        out
    }

    /// Parses a voice datagram into its header and Opus payload.
    pub fn decode(data: &[u8]) -> Result<(AudioHeader, &[u8]), PacketError> {
        match AudioHeader::decode_any(data)? {
            (AudioKind::Voice, header, opus) => Ok((header, opus)),
            (AudioKind::Share, ..) => Err(PacketError::UnknownType(PACKET_TYPE_SHARE_AUDIO)),
        }
    }

    /// Parses a voice or share audio datagram into its kind, header and Opus payload.
    pub fn decode_any(data: &[u8]) -> Result<(AudioKind, AudioHeader, &[u8]), PacketError> {
        if data.len() > MAX_DATAGRAM {
            return Err(PacketError::TooLarge);
        }
        if data.len() < HEADER_LEN {
            return Err(PacketError::TooShort);
        }
        let version = data[0] >> 4;
        if version != PACKET_VERSION {
            return Err(PacketError::BadVersion(version));
        }
        let kind = match data[0] & 0x0f {
            PACKET_TYPE_AUDIO => AudioKind::Voice,
            PACKET_TYPE_SHARE_AUDIO => AudioKind::Share,
            other => return Err(PacketError::UnknownType(other)),
        };
        let header = AudioHeader {
            voice_active: data[1] & FLAG_VOICE_ACTIVE != 0,
            sender_id: u16::from_be_bytes([data[2], data[3]]),
            timestamp: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
            sequence: u16::from_be_bytes([data[8], data[9]]),
            audio_level: data[10] & 0x7f,
        };
        Ok((kind, header, &data[HEADER_LEN..]))
    }
}

/// Overwrites the sender ID of an encoded datagram in place (what the server does).
pub fn set_sender_id(datagram: &mut [u8], sender_id: u16) {
    if datagram.len() >= 4 {
        datagram[2..4].copy_from_slice(&sender_id.to_be_bytes());
    }
}

/// The `audio_level` of a frame with this RMS (linear, full scale = 1.0).
pub fn audio_level(rms: f32) -> u8 {
    if rms.is_nan() || rms <= 0.0 {
        return LEVEL_SILENT;
    }
    let dbov = 20.0 * rms.log10();
    (-dbov).clamp(0.0, f32::from(LEVEL_SILENT)) as u8
}

/// Formats a SHA-256 digest as `"3F:A9:…"` (the form in `ready.voice` and `/voice/join`).
pub fn colon_hex(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(digest.len() * 3);
    for (i, &byte) in digest.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Screen share frames
// ---------------------------------------------------------------------------------------------

pub const PACKET_TYPE_VIDEO: u8 = 2;
/// A camera's frame: the same header and body as [`PACKET_TYPE_VIDEO`]. Clients and servers that
/// predate cameras drop it (unknown type).
pub const PACKET_TYPE_CAMERA: u8 = 4;
pub const VIDEO_HEADER_LEN: usize = 12;
/// Frames larger than this (header included) are dropped: room for a 4K keyframe.
pub const MAX_VIDEO_FRAME: usize = 2 * 1024 * 1024;
/// The largest a camera's frame and its sides may be. Smaller than a share's: cameras show without
/// being asked for, so nobody can wear out the whole room with one.
pub const MAX_CAMERA_FRAME: usize = 512 * 1024;
pub const MAX_CAMERA_DIMENSION: u16 = 1280;
/// Largest width and height a share may have (3840×2160 fits).
pub const MAX_VIDEO_DIMENSION: u16 = 3840;
/// A sharer sends at most this many frames per second on average; the server drops the rest.
pub const MAX_VIDEO_FPS: u32 = 60;
/// How many frames a sharer may send ahead of [`MAX_VIDEO_FPS`] (timer jitter, a frame that
/// left late followed by one on time) before the server drops any.
pub const VIDEO_BURST: u32 = 10;
/// QUIC flow control for screen shares, set by both ends: one stream (frame) may have two of the
/// largest frames in flight, the connection about half a second of a 4K share.
pub const VIDEO_STREAM_WINDOW: u32 = 2 * MAX_VIDEO_FRAME as u32;
pub const VIDEO_CONNECTION_WINDOW: u32 = 16 * 1024 * 1024;
/// What may wait in QUIC's send buffer: two of the largest frames. Much more would hide seconds
/// of a share from a slow connection, which should show as refused frames and a lower quality.
pub const VIDEO_SEND_WINDOW: u32 = 2 * MAX_VIDEO_FRAME as u32;

const FLAG_KEYFRAME: u8 = 1;
const FLAG_REFERENCE: u8 = 1 << 1;
const FLAG_RECOVERY: u8 = 1 << 2;
const FLAG_LOW: u8 = 1 << 3;
const CODEC_SHIFT: u8 = 4;
const CODEC_MASK: u8 = 0b11 << CODEC_SHIFT;

/// The video codec of a screen share's frames. H.264 is the one every client decodes; the
/// others only go to watchers who said they decode them (`auth`'s `decodes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    /// Best first: what a sharer uses when every watcher of its layer decodes it.
    pub const BEST_FIRST: [VideoCodec; 3] = [VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264];

    pub fn is_h264(&self) -> bool {
        *self == VideoCodec::H264
    }

    fn bits(self) -> u8 {
        match self {
            VideoCodec::H264 => 0,
            VideoCodec::Hevc => 1,
            VideoCodec::Av1 => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "H.264",
            VideoCodec::Hevc => "HEVC",
            VideoCodec::Av1 => "AV1",
        }
    }
}

/// Which of a share's two streams: the full one, or a small one (about 720p, 30 fps, always
/// H.264) for small tiles and watchers whose link cannot take the full one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoLayer {
    #[default]
    High,
    Low,
}

impl VideoLayer {
    pub fn is_high(&self) -> bool {
        *self == VideoLayer::High
    }
}

/// What a video shows. Someone can send both at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub enum VideoSource {
    #[default]
    Screen,
    Camera,
}

impl VideoSource {
    pub const ALL: [VideoSource; 2] = [VideoSource::Screen, VideoSource::Camera];
}

impl VideoHeader {
    /// Whether a frame of `len` bytes (this header included) keeps to what its source may send.
    pub fn fits(&self, len: usize) -> bool {
        match self.source {
            VideoSource::Screen => len <= MAX_VIDEO_FRAME,
            VideoSource::Camera => {
                len <= MAX_CAMERA_FRAME
                    && self.codec.is_h264()
                    && self.width <= MAX_CAMERA_DIMENSION
                    && self.height <= MAX_CAMERA_DIMENSION
            }
        }
    }
}

/// The header of a screen share or camera frame. One frame (an H.264 access unit in Annex B form) is
/// sent per QUIC unidirectional stream: the header, then the bitstream, then the end of the
/// stream.
///
/// ```text
/// offset size field
/// 0      1    version_and_type   high nibble = version (2), low nibble = type (2 = screen, 4 = camera)
/// 1      1    flags              bit0 = keyframe, bit1 = reference, bit2 = recovery,
///                                bit3 = low layer, bits 4-5 = codec (0 H.264, 1 HEVC, 2 AV1)
/// 2      2    sender_id          participant_id (the server overwrites it)
/// 4      2    width              pixels, even, 2..=3840
/// 6      2    height             pixels, even, 2..=3840
/// 8      4    timestamp          milliseconds since the share started
/// ```
///
/// A *reference* frame is kept by the encoder as its long-term reference; a *recovery* frame
/// refers to nothing older than the last reference frame. A watcher that lost frames but still
/// has that reference can carry on at a recovery frame, which is far smaller than a keyframe.
/// Older clients leave these bits at 0 and ignore them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoHeader {
    pub source: VideoSource,
    pub keyframe: bool,
    pub reference: bool,
    pub recovery: bool,
    /// A frame of the low layer ([`VideoLayer::Low`]).
    pub low: bool,
    pub codec: VideoCodec,
    pub sender_id: u16,
    pub width: u16,
    pub height: u16,
    pub timestamp: u32,
}

impl VideoHeader {
    pub fn encode(&self) -> [u8; VIDEO_HEADER_LEN] {
        let mut out = [0u8; VIDEO_HEADER_LEN];
        let kind = match self.source {
            VideoSource::Screen => PACKET_TYPE_VIDEO,
            VideoSource::Camera => PACKET_TYPE_CAMERA,
        };
        out[0] = (PACKET_VERSION << 4) | kind;
        let flag = |on: bool, bit: u8| if on { bit } else { 0 };
        out[1] = flag(self.keyframe, FLAG_KEYFRAME)
            | flag(self.reference, FLAG_REFERENCE)
            | flag(self.recovery, FLAG_RECOVERY)
            | flag(self.low, FLAG_LOW)
            | (self.codec.bits() << CODEC_SHIFT);
        out[2..4].copy_from_slice(&self.sender_id.to_be_bytes());
        out[4..6].copy_from_slice(&self.width.to_be_bytes());
        out[6..8].copy_from_slice(&self.height.to_be_bytes());
        out[8..12].copy_from_slice(&self.timestamp.to_be_bytes());
        out
    }

    /// Parses and checks a header (version, type, sizes).
    pub fn decode(data: &[u8]) -> Result<VideoHeader, PacketError> {
        if data.len() < VIDEO_HEADER_LEN {
            return Err(PacketError::TooShort);
        }
        let version = data[0] >> 4;
        if version != PACKET_VERSION {
            return Err(PacketError::BadVersion(version));
        }
        let source = match data[0] & 0x0f {
            PACKET_TYPE_VIDEO => VideoSource::Screen,
            PACKET_TYPE_CAMERA => VideoSource::Camera,
            other => return Err(PacketError::UnknownType(other)),
        };
        let codec = match (data[1] & CODEC_MASK) >> CODEC_SHIFT {
            0 => VideoCodec::H264,
            1 => VideoCodec::Hevc,
            2 => VideoCodec::Av1,
            other => return Err(PacketError::UnknownCodec(other)),
        };
        let header = VideoHeader {
            source,
            keyframe: data[1] & FLAG_KEYFRAME != 0,
            reference: data[1] & FLAG_REFERENCE != 0,
            recovery: data[1] & FLAG_RECOVERY != 0,
            low: data[1] & FLAG_LOW != 0,
            codec,
            sender_id: u16::from_be_bytes([data[2], data[3]]),
            width: u16::from_be_bytes([data[4], data[5]]),
            height: u16::from_be_bytes([data[6], data[7]]),
            timestamp: u32::from_be_bytes([data[8], data[9], data[10], data[11]]),
        };
        let size_ok = |n: u16| (2..=MAX_VIDEO_DIMENSION).contains(&n) && n.is_multiple_of(2);
        if !size_ok(header.width) || !size_ok(header.height) {
            return Err(PacketError::TooLarge);
        }
        Ok(header)
    }
}

/// Overwrites the sender ID of an encoded video header.
pub fn set_video_sender_id(header: &mut [u8], sender_id: u16) {
    if header.len() >= 4 {
        header[2..4].copy_from_slice(&sender_id.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn header_round_trips() {
        let header = AudioHeader {
            voice_active: true,
            sender_id: 0xBEEF,
            timestamp: 0xDEAD_BEEF,
            sequence: 65535,
            audio_level: 42,
        };
        let packet = header.encode(&[1, 2, 3]);
        assert_eq!(packet.len(), HEADER_LEN + 3);
        assert_eq!(
            &packet[..HEADER_LEN],
            &[0x21, 1, 0xBE, 0xEF, 0xDE, 0xAD, 0xBE, 0xEF, 0xFF, 0xFF, 42]
        );
        let (decoded, opus) = AudioHeader::decode(&packet).unwrap();
        assert_eq!(decoded, header);
        assert_eq!(opus, &[1, 2, 3]);
    }

    #[test]
    fn decode_rejects_bad_packets() {
        let ok = AudioHeader {
            voice_active: false,
            sender_id: 1,
            timestamp: 0,
            sequence: 0,
            audio_level: LEVEL_SILENT,
        }
        .encode(&[]);
        assert!(AudioHeader::decode(&ok).is_ok());
        assert_eq!(AudioHeader::decode(&ok[..10]), Err(PacketError::TooShort));
        let mut bad = ok.clone();
        bad[0] = 0x11;
        assert_eq!(AudioHeader::decode(&bad), Err(PacketError::BadVersion(1)));
        bad[0] = 0x22;
        assert_eq!(AudioHeader::decode(&bad), Err(PacketError::UnknownType(2)));
        let big = vec![0x21; MAX_DATAGRAM + 1];
        assert_eq!(AudioHeader::decode(&big), Err(PacketError::TooLarge));
        // Reserved flag bits are ignored.
        let mut flags = ok;
        flags[1] = 0xFE;
        assert!(!AudioHeader::decode(&flags).unwrap().0.voice_active);
    }

    #[test]
    fn share_audio_is_its_own_type() {
        let header = AudioHeader {
            voice_active: true,
            sender_id: 4,
            timestamp: 48_000,
            sequence: 9,
            audio_level: 20,
        };
        let share = header.encode_as(AudioKind::Share, &[1, 2]);
        assert_eq!(share[0], (PACKET_VERSION << 4) | PACKET_TYPE_SHARE_AUDIO);
        assert_eq!(
            AudioHeader::decode_any(&share),
            Ok((AudioKind::Share, header, &[1u8, 2][..]))
        );
        // Voice-only decoding (what older clients and servers do) drops it.
        assert_eq!(
            AudioHeader::decode(&share),
            Err(PacketError::UnknownType(PACKET_TYPE_SHARE_AUDIO))
        );
        let voice = header.encode(&[1, 2]);
        assert_eq!(AudioHeader::decode_any(&voice).unwrap().0, AudioKind::Voice);
        // The sender ID sits in the same place.
        let mut share = share;
        set_sender_id(&mut share, 77);
        assert_eq!(AudioHeader::decode_any(&share).unwrap().1.sender_id, 77);
    }

    #[test]
    fn sender_id_is_overwritten() {
        let mut packet = AudioHeader {
            voice_active: true,
            sender_id: 7,
            timestamp: 1,
            sequence: 2,
            audio_level: 3,
        }
        .encode(&[9]);
        set_sender_id(&mut packet, 300);
        assert_eq!(AudioHeader::decode(&packet).unwrap().0.sender_id, 300);
    }

    #[test]
    fn audio_levels() {
        assert_eq!(audio_level(0.0), LEVEL_SILENT);
        assert_eq!(audio_level(f32::NAN), LEVEL_SILENT);
        assert_eq!(audio_level(1.0), 0);
        assert_eq!(audio_level(0.1), 20);
        assert_eq!(audio_level(1e-9), LEVEL_SILENT);
    }

    #[test]
    fn control_messages_use_the_envelope() {
        let msg = ClientControl::Auth {
            token: "t".into(),
            self_mute: false,
            self_deaf: true,
            decodes: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(&msg).unwrap(),
            json!({ "op": "auth", "d": { "token": "t", "self_mute": false, "self_deaf": true } })
        );
        assert_eq!(
            serde_json::to_value(ClientControl::Leave {}).unwrap(),
            json!({ "op": "leave", "d": {} })
        );
        let ready = ServerControl::Ready {
            participant_id: 1,
            room_id: Id(5),
            bitrate: 64000,
            participants: vec![Participant {
                participant_id: 2,
                user_id: Id(9),
            }],
            sharing: vec![2],
            share_audio: true,
            cameras: false,
            filming: vec![],
        };
        let value = serde_json::to_value(&ready).unwrap();
        assert_eq!(value["d"]["participants"][0]["user_id"], "9");
        assert_eq!(value["d"]["share_audio"], true);
        assert_eq!(
            serde_json::from_value::<ServerControl>(value).unwrap(),
            ready
        );
        assert_eq!(
            serde_json::to_value(ServerControl::Kicked {
                reason: KickReason::JoinedElsewhere
            })
            .unwrap(),
            json!({ "op": "kicked", "d": { "reason": "joined_elsewhere" } })
        );
    }

    #[test]
    fn frames_have_a_length_prefix() {
        let frame = encode_frame(&ClientControl::Ping { t: 1 });
        let len = frame_len(frame[..4].try_into().unwrap()).unwrap();
        assert_eq!(len, frame.len() - 4);
        let msg: ClientControl = serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(msg, ClientControl::Ping { t: 1 });
        assert_eq!(frame_len(u32::MAX.to_be_bytes()), None);
    }

    #[test]
    fn colon_hex_format() {
        assert_eq!(colon_hex(&[0x3f, 0xa9, 0x01]), "3F:A9:01");
    }

    #[test]
    fn video_headers_round_trip_and_are_checked() {
        let header = VideoHeader {
            keyframe: true,
            sender_id: 7,
            width: 1280,
            height: 720,
            timestamp: 123_456,
            ..VideoHeader::default()
        };
        let mut bytes = header.encode().to_vec();
        assert_eq!(VideoHeader::decode(&bytes), Ok(header));
        // An older client's header: only the keyframe bit.
        assert_eq!(bytes[1], 1);
        for codec in VideoCodec::BEST_FIRST {
            let new = VideoHeader {
                keyframe: false,
                reference: true,
                recovery: true,
                low: true,
                codec,
                ..header
            };
            assert_eq!(VideoHeader::decode(&new.encode()), Ok(new));
        }
        let mut unknown = bytes.clone();
        unknown[1] |= 0b11 << 4;
        assert_eq!(
            VideoHeader::decode(&unknown),
            Err(PacketError::UnknownCodec(3))
        );
        set_video_sender_id(&mut bytes, 9);
        assert_eq!(VideoHeader::decode(&bytes).unwrap().sender_id, 9);
        assert_eq!(
            VideoHeader::decode(&bytes[..11]),
            Err(PacketError::TooShort)
        );
        let mut audio = bytes.clone();
        audio[0] = (PACKET_VERSION << 4) | PACKET_TYPE_AUDIO;
        assert_eq!(
            VideoHeader::decode(&audio),
            Err(PacketError::UnknownType(1))
        );
        for (w, h) in [(0, 720), (1281, 720), (4000, 720), (1280, 0)] {
            let bad = VideoHeader {
                width: w,
                height: h,
                ..header
            };
            assert!(VideoHeader::decode(&bad.encode()).is_err(), "{w}x{h}");
        }
    }

    #[test]
    fn share_control_messages_round_trip() {
        for msg in [
            ClientControl::ShareStart {
                low_layer: false,
                encodes: Vec::new(),
            },
            ClientControl::ShareStart {
                low_layer: true,
                encodes: vec![VideoCodec::Hevc],
            },
            ClientControl::ShareStop {},
            ClientControl::Watch {
                participant_id: 3,
                watching: true,
                layer: VideoLayer::High,
            },
            ClientControl::Watch {
                participant_id: 3,
                watching: true,
                layer: VideoLayer::Low,
            },
            ClientControl::RequestKeyframe { participant_id: 3 },
        ] {
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<ClientControl>(&json).unwrap(), msg);
        }
        let ready: ServerControl = serde_json::from_str(
            r#"{"op":"ready","d":{"participant_id":1,"room_id":"5","bitrate":64000,"participants":[]}}"#,
        )
        .unwrap();
        assert!(matches!(ready, ServerControl::Ready { sharing, .. } if sharing.is_empty()));
        let watchers = ServerControl::ShareWatchers {
            count: 2,
            low: None,
            codec: VideoCodec::H264,
        };
        let json = serde_json::to_string(&watchers).unwrap();
        assert_eq!(json, r#"{"op":"share_watchers","d":{"count":2}}"#);
        assert_eq!(
            serde_json::from_str::<ServerControl>(&json).unwrap(),
            watchers
        );
        // Older messages still read, and newer fields read where an older client ignores them.
        assert_eq!(
            serde_json::from_str::<ClientControl>(r#"{"op":"share_start","d":{}}"#).unwrap(),
            ClientControl::ShareStart {
                low_layer: false,
                encodes: Vec::new()
            }
        );
        assert_eq!(
            serde_json::from_str::<ServerControl>(r#"{"op":"keyframe_requested","d":{}}"#).unwrap(),
            ServerControl::KeyframeRequested {
                layer: VideoLayer::High,
                recovery: false
            }
        );
        let newer = ServerControl::ShareWatchers {
            count: 3,
            low: Some(1),
            codec: VideoCodec::Hevc,
        };
        let json = serde_json::to_string(&newer).unwrap();
        assert_eq!(
            json,
            r#"{"op":"share_watchers","d":{"count":3,"low":1,"codec":"hevc"}}"#
        );
        assert_eq!(serde_json::from_str::<ServerControl>(&json).unwrap(), newer);
        // A codec this version does not know is dropped, not an error.
        let auth: ClientControl = serde_json::from_str(
            r#"{"op":"auth","d":{"token":"t","self_mute":false,"self_deaf":false,"decodes":["vvc","hevc"]}}"#,
        )
        .unwrap();
        assert!(
            matches!(auth, ClientControl::Auth { decodes, .. } if decodes == [VideoCodec::Hevc])
        );
    }
}
