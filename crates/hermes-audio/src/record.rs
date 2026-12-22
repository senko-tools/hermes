//! Voice messages: the processed microphone signal as an Ogg Opus file (RFC 7845), which any
//! player opens, and how loud it was along the way.

use std::sync::{Arc, Mutex, PoisonError};

use crate::codec::Encoder;
use crate::{FRAME, SAMPLE_RATE, dsp};

/// The longest voice message. A recording stops growing there.
pub const MAX_RECORDING_MS: u64 = 10 * 60 * 1000;

/// Plenty for speech: about 240 kB a minute.
const BITRATE: u32 = 32_000;
const FRAME_MS: u64 = FRAME as u64 * 1000 / SAMPLE_RATE as u64;
/// Packets per page: a second.
const PAGE_PACKETS: usize = 50;

/// A finished voice message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    /// An `audio/ogg` file.
    pub ogg: Vec<u8>,
    pub duration_ms: u64,
    /// How loud each 20 ms was, 0 to 255 for -45 to -3 dB.
    pub levels: Vec<u8>,
}

/// The recorder going on, shared between the engine and whichever capture runs: a change of
/// microphone goes on with the same recording.
pub(crate) type Shared = Arc<Mutex<Option<Recorder>>>;

pub(crate) struct Recorder {
    encoder: Encoder,
    packets: Vec<Vec<u8>>,
    levels: Vec<u8>,
    /// Samples the encoder adds before the first real one.
    pre_skip: u16,
}

impl Recorder {
    pub fn new() -> Self {
        let mut encoder = Encoder::new(BITRATE);
        // Nothing gets lost in a file, and every frame has to be in it.
        encoder.set_options(false, false);
        let pre_skip = encoder.lookahead();
        Recorder {
            encoder,
            packets: Vec::new(),
            levels: Vec::new(),
            pre_skip,
        }
    }

    pub fn push(&mut self, frame: &[f32; FRAME]) {
        if self.duration_ms() >= MAX_RECORDING_MS {
            return;
        }
        if let Some(packet) = self.encoder.encode(frame) {
            self.packets.push(packet.to_vec());
            let level = (dsp::to_db(dsp::rms(frame)) + 45.) / 42.;
            self.levels.push((level.clamp(0., 1.) * 255.).round() as u8);
        }
    }

    fn duration_ms(&self) -> u64 {
        self.packets.len() as u64 * FRAME_MS
    }

    /// `None` when nothing was recorded.
    pub fn finish(mut self) -> Option<Recording> {
        if self.packets.is_empty() {
            return None;
        }
        let duration_ms = self.duration_ms();
        // The encoder is late by `pre_skip`: one more frame brings out the end.
        if let Some(packet) = self.encoder.encode(&[0.; FRAME]) {
            self.packets.push(packet.to_vec());
        }
        let samples = duration_ms * u64::from(SAMPLE_RATE) / 1000;
        Some(Recording {
            ogg: ogg_opus(&self.packets, self.pre_skip, samples),
            duration_ms,
            levels: self.levels,
        })
    }
}

pub(crate) fn push(shared: &Shared, frame: &[f32; FRAME]) {
    if let Some(recorder) = shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        recorder.push(frame);
    }
}

/// Ogg pages: the two headers, then the packets. The last page says where the sound really ends.
fn ogg_opus(packets: &[Vec<u8>], pre_skip: u16, samples: u64) -> Vec<u8> {
    let serial = crate::capture::rand_u32();
    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend(pre_skip.to_le_bytes());
    head.extend(SAMPLE_RATE.to_le_bytes());
    // No gain, and the plain mono layout.
    head.extend([0, 0, 0]);
    let vendor = b"Hermes";
    let mut tags = b"OpusTags".to_vec();
    tags.extend((vendor.len() as u32).to_le_bytes());
    tags.extend(vendor);
    tags.extend(0u32.to_le_bytes());

    let mut out = Vec::new();
    page(&mut out, serial, 0, FIRST, 0, &[head]);
    page(&mut out, serial, 1, 0, 0, &[tags]);
    let pages = packets.chunks(PAGE_PACKETS);
    let count = pages.len();
    let mut position = 0u64;
    for (n, chunk) in pages.enumerate() {
        position += (chunk.len() * FRAME) as u64;
        let last = n + 1 == count;
        let end = u64::from(pre_skip) + samples;
        let granule = if last { position.min(end) } else { position };
        let flags = if last { LAST } else { 0 };
        page(&mut out, serial, n as u32 + 2, flags, granule, chunk);
    }
    out
}

const FIRST: u8 = 2;
const LAST: u8 = 4;

fn page(
    out: &mut Vec<u8>,
    serial: u32,
    sequence: u32,
    flags: u8,
    granule: u64,
    packets: &[Vec<u8>],
) {
    // Each packet is cut into 255-byte pieces; a shorter one (maybe empty) ends it.
    let mut lacing = Vec::new();
    for packet in packets {
        lacing.extend(std::iter::repeat_n(255u8, packet.len() / 255));
        lacing.push((packet.len() % 255) as u8);
    }
    debug_assert!(lacing.len() <= 255, "a page holds 255 pieces");
    let start = out.len();
    out.extend(b"OggS\x00");
    out.push(flags);
    out.extend(granule.to_le_bytes());
    out.extend(serial.to_le_bytes());
    out.extend(sequence.to_le_bytes());
    out.extend([0; 4]);
    out.push(lacing.len() as u8);
    out.extend(&lacing);
    for packet in packets {
        out.extend(packet);
    }
    let crc = crc(&out[start..]);
    out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
}

/// Ogg's CRC-32: not reflected, no inversion.
fn crc(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0u32, |crc, byte| {
        (0..8).fold(crc ^ (u32::from(*byte) << 24), |crc, _| {
            (crc << 1) ^ if crc >> 31 == 1 { 0x04c1_1db7 } else { 0 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Decoder;

    /// The packets and the last position of a file, checking every page on the way.
    fn read(ogg: &[u8]) -> (Vec<Vec<u8>>, u64) {
        let (mut at, mut packets, mut last) = (0, Vec::new(), 0);
        let mut sequence = 0u32;
        while at < ogg.len() {
            assert_eq!(&ogg[at..at + 5], b"OggS\x00");
            let pieces = ogg[at + 26] as usize;
            let lacing = &ogg[at + 27..at + 27 + pieces];
            let size: usize = lacing.iter().map(|l| usize::from(*l)).sum();
            let end = at + 27 + pieces + size;
            let mut whole = ogg[at..end].to_vec();
            let said = u32::from_le_bytes(whole[22..26].try_into().unwrap());
            whole[22..26].fill(0);
            assert_eq!(crc(&whole), said, "page {sequence}");
            let number = u32::from_le_bytes(whole[18..22].try_into().unwrap());
            assert_eq!(number, sequence);
            sequence += 1;
            last = u64::from_le_bytes(whole[6..14].try_into().unwrap());
            let mut from = at + 27 + pieces;
            let mut packet = Vec::new();
            for l in lacing {
                packet.extend(&ogg[from..from + usize::from(*l)]);
                from += usize::from(*l);
                if *l < 255 {
                    packets.push(std::mem::take(&mut packet));
                }
            }
            at = end;
        }
        assert_eq!(ogg[5], FIRST);
        (packets, last)
    }

    #[test]
    fn the_crc_is_oggs() {
        assert_eq!(crc(b"123456789"), 0x89a1_897f);
    }

    #[test]
    fn a_recording_is_a_whole_ogg_opus_file() {
        let mut recorder = Recorder::new();
        let tone = crate::capture::tests::tone(SAMPLE_RATE, 2.5, 0.3);
        for frame in tone.as_chunks::<FRAME>().0.iter().take(125) {
            recorder.push(frame);
        }
        let recording = recorder.finish().unwrap();
        assert_eq!(recording.duration_ms, 2500);
        assert_eq!(recording.levels.len(), 125);
        assert!(recording.levels[60] > 150, "{}", recording.levels[60]);
        let (packets, end) = read(&recording.ogg);
        assert!(packets[0].starts_with(b"OpusHead"));
        assert!(packets[1].starts_with(b"OpusTags"));
        assert_eq!(packets.len(), 2 + 126);
        let pre_skip = u64::from(u16::from_le_bytes(packets[0][10..12].try_into().unwrap()));
        assert_eq!(end, pre_skip + 120_000, "exactly 2.5 s after the pre-skip");
        // It is the tone that comes back.
        let (mut decoder, mut out) = (Decoder::default(), [0.; FRAME]);
        for packet in &packets[2..60] {
            decoder.decode(packet, &mut out);
        }
        assert!(dsp::rms(&out) > 0.1);
    }

    #[test]
    fn it_stops_growing_at_the_limit_and_nothing_is_no_recording() {
        assert_eq!(Recorder::new().finish(), None);
        let mut recorder = Recorder::new();
        let frames = (MAX_RECORDING_MS / FRAME_MS) as usize;
        recorder.packets = vec![vec![0]; frames];
        recorder.push(&[0.; FRAME]);
        assert_eq!(recorder.packets.len(), frames);
    }
}
