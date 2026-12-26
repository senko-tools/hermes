//! The audio engine: one worker thread that owns the device streams (or a virtual device), the
//! capture and playback pipelines, and reports packets to send, speaking changes, the input
//! level and device changes through a callback.
//!
//! Devices are opened only when needed: the input while transmitting, metering or testing the
//! microphone; the output while transmitting, testing, or a sound plays. A stream error that
//! means the device is gone rebuilds the stream on the default device (PLAN.md 12.5).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ringbuf::traits::{Consumer, Observer, Producer};

use crate::capture::Capture;
use crate::devices::{self, Input, Output};
use crate::playback::{Playback, VoiceLoss, VoiceLossCount};
use crate::record::{self, Recorder, Recording};
use crate::sounds::Sound;
use crate::{AudioSettings, FRAME, SAMPLE_RATE};

/// Participant ID used for the microphone test loopback.
const MIC_TEST: u16 = u16::MAX;
/// The output ring is topped up to this much audio.
const OUTPUT_TARGET: Duration = Duration::from_millis(30);
/// The output closes after this long with nothing to play.
const OUTPUT_IDLE: Duration = Duration::from_secs(3);
/// How long to wait before trying again a device that failed this many times in a row: soon at
/// first, then every 10 seconds.
fn retry_after(failures: u32) -> Duration {
    Duration::from_secs(match failures {
        0 | 1 => 1,
        2 => 2,
        3 => 5,
        _ => 10,
    })
}

/// When a device that could not be opened is tried again, and how often it failed in a row.
#[derive(Debug, Default, Clone, Copy)]
struct Retry {
    last: Option<Instant>,
    failures: u32,
}

impl Retry {
    fn due(&self) -> bool {
        self.last
            .is_none_or(|t| t.elapsed() >= retry_after(self.failures))
    }

    /// Notes a failure; `true` for the first of a streak, the one worth telling about.
    fn failed(&mut self) -> bool {
        self.failures += 1;
        self.last = Some(Instant::now());
        self.failures == 1
    }

    /// Starts over; `true` if the device had been failing.
    fn reset(&mut self) -> bool {
        std::mem::take(self).failures > 0
    }
}

/// Opens devices on a thread of its own: a Bluetooth microphone can take a second, in which the
/// engine has to go on playing. It lives as long as the engine, as what it opened needs it.
#[derive(Default)]
struct Opener(Option<mpsc::Sender<Box<dyn FnOnce() + Send>>>);

impl Opener {
    fn run(&mut self, work: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        if self.0.is_none() {
            let (ask, asked) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
            std::thread::Builder::new()
                .name("audio-devices".into())
                .spawn(move || asked.into_iter().for_each(|work| work()))
                .map_err(|e| e.to_string())?;
            self.0 = Some(ask);
        }
        let sent = self.0.as_ref().is_some_and(|ask| ask.send(work).is_ok());
        if sent {
            Ok(())
        } else {
            self.0 = None;
            Err("the audio device thread stopped".into())
        }
    }
}

/// A device being opened, and whether the default one stands in for the one asked for.
type Answer<T> = Result<(T, bool), String>;

struct Opening<T>(Option<mpsc::Receiver<Answer<T>>>);

impl<T: Opened + Send + 'static> Opening<T> {
    /// Asks for the device, or looks whether it is there by now.
    fn poll(&mut self, opener: &mut Opener, name: Option<&str>, input: bool) -> Option<Answer<T>> {
        let Some(waiting) = &self.0 else {
            let (done, waiting) = mpsc::channel();
            let name = name.map(str::to_owned);
            let work = Box::new(move || {
                // Nobody waits any more: it closes again.
                let _ = done.send(open_with_fallback::<T>(name.as_deref(), input));
            });
            if let Err(err) = opener.run(work) {
                return Some(Err(err));
            }
            self.0 = Some(waiting);
            return None;
        };
        let result = match waiting.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("the device could not be opened".into()),
        };
        self.0 = None;
        Some(result)
    }

    fn cancel(&mut self) {
        self.0 = None;
    }
}

/// How often a chosen device that is missing is looked for.
const DEVICE_CHECK_EVERY: Duration = Duration::from_secs(5);
/// The shortest time between input level reports while metering: less than the 20 ms tick, so every
/// tick reports (one frame of audio, 50 times a second).
const LEVEL_INTERVAL: Duration = Duration::from_millis(15);
const TICK: Duration = Duration::from_millis(20);

/// A device replacement for headless use (the voicebot, tests): 48 kHz mono in 20 ms frames,
/// driven in real time by the engine.
pub trait VirtualIo: Send {
    /// Fills one frame of microphone input.
    fn read(&mut self, frame: &mut [f32; FRAME]);
    /// Receives one frame of mixed output.
    fn write(&mut self, frame: &[f32; FRAME]);
}

pub enum Io {
    Devices,
    Virtual(Box<dyn VirtualIo>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AudioEvent {
    /// A datagram to send to the voice server.
    Packet(Vec<u8>),
    /// `participant: None` is yourself (the gate).
    Speaking {
        participant: Option<u16>,
        speaking: bool,
    },
    /// The processed microphone signal, 50 times a second while metering: its level in dBFS,
    /// and whether it would go through (the gate is open: voice activity, push-to-talk held,
    /// the hold time, not muted).
    InputLevel { db: f32, open: bool },
    /// A device was lost (or the chosen one is missing) and another one is used.
    DeviceChanged { input: bool, name: String },
    /// No device could be opened. Sent once when the trouble starts, not for every retry.
    DeviceError {
        input: bool,
        problem: DeviceProblem,
        message: String,
    },
    /// A device that could not be opened works again.
    DeviceRecovered { input: bool },
}

/// Why a device could not be opened, in words a person can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProblem {
    /// The system's privacy settings keep apps from it.
    Blocked,
    /// Another app holds it.
    InUse,
    /// It is unplugged, or there is none (also inside a sandbox without audio access).
    Missing,
    Other,
}

impl DeviceProblem {
    /// Reads the error text of the device layer (WASAPI, PulseAudio, ALSA).
    pub fn classify(message: &str) -> DeviceProblem {
        let m = message.to_lowercase();
        let any = |words: &[&str]| words.iter().any(|w| m.contains(w));
        if any(&[
            "access is denied",
            "access denied",
            "0x80070005",
            "permission denied",
        ]) {
            DeviceProblem::Blocked
        } else if any(&["in use", "0x8889000a", "busy", "exclusive"]) {
            DeviceProblem::InUse
        } else if any(&[
            "no input device",
            "no output device",
            "not found",
            "not available",
            "no such",
            "0x88890004",
            "invalidated",
        ]) {
            DeviceProblem::Missing
        } else {
            DeviceProblem::Other
        }
    }
}

enum Command {
    Settings(Box<AudioSettings>),
    Transmit(bool),
    Bitrate(u32),
    SelfMute(bool),
    SelfDeaf(bool),
    Ptt(bool),
    Receive(u16, Vec<u8>),
    ReceiveShare(u16, Vec<u8>),
    ShareVolume(u16, f32),
    RemoveShare(u16),
    RemoveParticipant(u16),
    ClearParticipants,
    Volume(u16, f32),
    LocalMute(u16, bool),
    Sound(Sound),
    StopSounds,
    MicTest(bool),
    Meter(bool),
    Record,
    /// Ends the recording and hands it over; `None` throws it away.
    StopRecording(Option<Sender<Option<Recording>>>),
}

/// Handle to the worker thread; dropping it stops the thread and closes the devices.
pub struct Engine {
    tx: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
    loss: Arc<VoiceLoss>,
}

impl Engine {
    pub fn start(
        io: Io,
        settings: AudioSettings,
        events: impl Fn(AudioEvent) + Send + 'static,
    ) -> Engine {
        let (tx, rx) = mpsc::channel();
        let loss = Arc::new(VoiceLoss::default());
        let worker_loss = loss.clone();
        let thread = thread::Builder::new()
            .name("hermes-audio".into())
            .spawn(move || Worker::new(io, settings, Box::new(events), worker_loss).run(&rx))
            .expect("can spawn the audio thread");
        Engine {
            tx: Some(tx),
            thread: Some(thread),
            loss,
        }
    }

    /// Voice frames heard from others since the engine started, and how many did not arrive.
    pub fn voice_loss(&self) -> VoiceLossCount {
        self.loss.snapshot()
    }

    fn send(&self, command: Command) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(command);
        }
    }

    pub fn set_settings(&self, settings: AudioSettings) {
        self.send(Command::Settings(Box::new(settings)));
    }

    /// Capture and send while in a voice room.
    pub fn set_transmitting(&self, on: bool) {
        self.send(Command::Transmit(on));
    }

    pub fn set_bitrate(&self, bitrate: u32) {
        self.send(Command::Bitrate(bitrate));
    }

    pub fn set_self_mute(&self, on: bool) {
        self.send(Command::SelfMute(on));
    }

    /// Deafened: nobody is played (sounds still are).
    pub fn set_self_deaf(&self, on: bool) {
        self.send(Command::SelfDeaf(on));
    }

    pub fn set_ptt(&self, pressed: bool) {
        self.send(Command::Ptt(pressed));
    }

    /// A datagram received from the voice server (its sender ID is the participant).
    pub fn receive(&self, participant: u16, datagram: Vec<u8>) {
        self.send(Command::Receive(participant, datagram));
    }

    /// A share audio datagram of `participant`'s screen share.
    pub fn receive_share(&self, participant: u16, datagram: Vec<u8>) {
        self.send(Command::ReceiveShare(participant, datagram));
    }

    /// The volume of `participant`'s screen share sound, as a slider position.
    pub fn set_share_volume(&self, participant: u16, volume: f32) {
        self.send(Command::ShareVolume(
            participant,
            crate::volume_gain(volume),
        ));
    }

    /// Stops playing `participant`'s screen share sound (no longer watched, or stopped).
    pub fn remove_share(&self, participant: u16) {
        self.send(Command::RemoveShare(participant));
    }

    pub fn remove_participant(&self, participant: u16) {
        self.send(Command::RemoveParticipant(participant));
    }

    pub fn clear_participants(&self) {
        self.send(Command::ClearParticipants);
    }

    /// A participant's volume, as a slider position.
    pub fn set_volume(&self, participant: u16, volume: f32) {
        self.send(Command::Volume(participant, crate::volume_gain(volume)));
    }

    pub fn set_local_mute(&self, participant: u16, muted: bool) {
        self.send(Command::LocalMute(participant, muted));
    }

    pub fn play_sound(&self, sound: Sound) {
        self.send(Command::Sound(sound));
    }

    pub fn stop_sounds(&self) {
        self.send(Command::StopSounds);
    }

    /// Plays your processed microphone back to you.
    pub fn set_mic_test(&self, on: bool) {
        self.send(Command::MicTest(on));
    }

    /// Starts recording a voice message (opens the microphone). A call going on does not hear
    /// it.
    pub fn start_recording(&self) {
        self.send(Command::Record);
    }

    /// Ends the recording. It arrives in the returned channel, `None` if nothing was heard.
    pub fn finish_recording(&self) -> Receiver<Option<Recording>> {
        let (tx, rx) = mpsc::channel();
        self.send(Command::StopRecording(Some(tx)));
        rx
    }

    /// Ends the recording and throws it away.
    pub fn cancel_recording(&self) {
        self.send(Command::StopRecording(None));
    }

    /// Reports [`AudioEvent::InputLevel`] 50 times a second (opens the microphone).
    pub fn set_level_meter(&self, on: bool) {
        self.send(Command::Meter(on));
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Where audio goes in and out. There is one per engine, so the size difference does not matter.
#[allow(clippy::large_enum_variant)]
enum Backend {
    Devices {
        input: Option<(Input, Capture)>,
        output: Option<(Output, Playback)>,
        input_retry: Retry,
        output_retry: Retry,
        input_opening: Opening<Input>,
        output_opening: Opening<Output>,
        input_buf: Vec<f32>,
        /// Packet numbers, kept across changes of microphone.
        sequence: Arc<AtomicU16>,
    },
    Virtual {
        io: Box<dyn VirtualIo>,
        capture: Capture,
        playback: Playback,
        frame: [f32; FRAME],
    },
}

struct Worker {
    /// When the chosen devices were last looked for.
    device_check: Instant,
    settings: AudioSettings,
    events: Box<dyn Fn(AudioEvent) + Send>,
    backend: Backend,
    /// After the streams: its thread ends once they are closed.
    opener: Opener,
    transmitting: bool,
    mic_test: bool,
    meter: bool,
    recording: bool,
    recorder: record::Shared,
    self_mute: bool,
    self_deaf: bool,
    ptt: bool,
    bitrate: u32,
    volumes: HashMap<u16, f32>,
    share_volumes: HashMap<u16, f32>,
    local_mutes: HashMap<u16, bool>,
    speaking: HashMap<Option<u16>, bool>,
    /// Sounds requested while the output was closed.
    pending_sounds: Vec<Sound>,
    last_level: Instant,
    output_idle_since: Option<Instant>,
    started: Instant,
    /// Voice frames and losses, read by [`Engine::voice_loss`].
    loss: Arc<VoiceLoss>,
}

impl Worker {
    fn new(
        io: Io,
        settings: AudioSettings,
        events: Box<dyn Fn(AudioEvent) + Send>,
        loss: Arc<VoiceLoss>,
    ) -> Self {
        let bitrate = 64_000;
        let recorder = record::Shared::default();
        let backend = match io {
            Io::Devices => Backend::Devices {
                input: None,
                output: None,
                input_retry: Retry::default(),
                output_retry: Retry::default(),
                input_opening: Opening(None),
                output_opening: Opening(None),
                input_buf: vec![0.0; 48_000],
                sequence: Arc::default(),
            },
            Io::Virtual(io) => Backend::Virtual {
                io,
                capture: Capture::new(SAMPLE_RATE, 1, &settings, bitrate)
                    .recording_to(recorder.clone()),
                playback: {
                    let mut playback = Playback::new(SAMPLE_RATE);
                    playback.loss = loss.clone();
                    playback
                },
                frame: [0.0; FRAME],
            },
        };
        let mut worker = Worker {
            device_check: Instant::now(),
            settings,
            events,
            backend,
            opener: Opener::default(),
            transmitting: false,
            mic_test: false,
            meter: false,
            recording: false,
            recorder,
            self_mute: false,
            self_deaf: false,
            ptt: false,
            bitrate,
            volumes: HashMap::new(),
            share_volumes: HashMap::new(),
            local_mutes: HashMap::new(),
            speaking: HashMap::new(),
            pending_sounds: Vec::new(),
            last_level: Instant::now(),
            output_idle_since: None,
            started: Instant::now(),
            loss,
        };
        worker.configure();
        worker
    }

    fn recorder(&self) -> std::sync::MutexGuard<'_, Option<Recorder>> {
        self.recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn now_ms(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }

    fn run(mut self, rx: &Receiver<Command>) {
        let mut next_tick = Instant::now();
        loop {
            // Devices are polled every 5 ms; the virtual device runs in 20 ms steps.
            let wait = match self.backend {
                Backend::Devices { .. } => Duration::from_millis(5),
                Backend::Virtual { .. } => next_tick.saturating_duration_since(Instant::now()),
            };
            match rx.recv_timeout(wait) {
                Ok(command) => {
                    self.handle(command);
                    while let Ok(command) = rx.try_recv() {
                        self.handle(command);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            match self.backend {
                Backend::Devices { .. } => self.step_devices(),
                Backend::Virtual { .. } => {
                    let now = Instant::now();
                    if now >= next_tick {
                        self.step_virtual();
                        next_tick += TICK;
                        // Far behind (the machine was suspended): do not catch up.
                        if now > next_tick + Duration::from_millis(200) {
                            next_tick = now + TICK;
                        }
                    }
                }
            }
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Settings(settings) => {
                let devices_changed = settings.input_device != self.settings.input_device
                    || settings.output_device != self.settings.output_device;
                self.settings = *settings;
                if devices_changed
                    && let Backend::Devices {
                        input,
                        output,
                        input_opening,
                        output_opening,
                        ..
                    } = &mut self.backend
                {
                    *input = None;
                    *output = None;
                    input_opening.cancel();
                    output_opening.cancel();
                }
                self.configure();
            }
            Command::Transmit(on) => {
                self.transmitting = on;
                if !on {
                    self.with_playback(Playback::clear);
                }
            }
            Command::Bitrate(bitrate) => {
                self.bitrate = bitrate;
                self.configure();
            }
            Command::SelfMute(on) => {
                self.self_mute = on;
                self.configure();
            }
            Command::SelfDeaf(on) => {
                self.self_deaf = on;
                self.configure();
            }
            Command::Ptt(pressed) => {
                self.ptt = pressed;
                self.with_capture(|c| c.gate.set_ptt(pressed));
            }
            Command::Receive(participant, datagram) => {
                let now = self.now_ms();
                let volume = self.volumes.get(&participant).copied().unwrap_or(1.0);
                let muted = self.local_mutes.get(&participant).copied().unwrap_or(false);
                self.with_playback(|p| {
                    p.push(participant, datagram, now, volume);
                    if muted {
                        p.set_muted(participant, true);
                    }
                });
            }
            Command::ReceiveShare(participant, datagram) => {
                let now = self.now_ms();
                let volume = self.share_volumes.get(&participant).copied().unwrap_or(1.0);
                self.with_playback(|p| p.push_share(participant, datagram, now, volume));
            }
            Command::ShareVolume(participant, volume) => {
                self.share_volumes.insert(participant, volume);
                self.with_playback(|p| p.set_share_volume(participant, volume));
            }
            Command::RemoveShare(participant) => {
                self.with_playback(|p| p.remove_share(participant));
            }
            Command::RemoveParticipant(participant) => {
                self.with_playback(|p| p.remove(participant));
                if self.speaking.remove(&Some(participant)) == Some(true) {
                    (self.events)(AudioEvent::Speaking {
                        participant: Some(participant),
                        speaking: false,
                    });
                }
            }
            Command::ClearParticipants => {
                self.with_playback(Playback::clear);
            }
            Command::Volume(participant, volume) => {
                self.volumes.insert(participant, volume);
                self.with_playback(|p| p.set_volume(participant, volume));
            }
            Command::LocalMute(participant, muted) => {
                self.local_mutes.insert(participant, muted);
                self.with_playback(|p| p.set_muted(participant, muted));
            }
            Command::Sound(sound) => {
                let mut played = false;
                self.with_playback(|p| {
                    p.play_sound(sound);
                    played = true;
                });
                if !played && self.settings.sounds {
                    self.pending_sounds.push(sound);
                }
            }
            Command::StopSounds => {
                self.pending_sounds.clear();
                self.with_playback(Playback::stop_sounds);
            }
            Command::MicTest(on) => {
                self.mic_test = on;
                if !on {
                    self.with_playback(|p| p.remove(MIC_TEST));
                }
            }
            Command::Meter(on) => self.meter = on,
            Command::Record => {
                self.recording = true;
                *self.recorder() = Some(Recorder::new());
            }
            Command::StopRecording(to) => {
                self.recording = false;
                let done = self.recorder().take();
                if let Some(to) = to {
                    let _ = to.send(done.and_then(Recorder::finish));
                }
            }
        }
    }

    /// Pushes settings and flags into the pipelines.
    fn configure(&mut self) {
        let (settings, bitrate, mute, deaf, ptt) = (
            self.settings.clone(),
            self.bitrate,
            self.self_mute,
            self.self_deaf,
            self.ptt,
        );
        self.with_capture(|c| {
            c.apply(&settings);
            c.set_bitrate(bitrate);
            c.gate.muted = mute;
            c.gate.set_ptt(ptt);
        });
        self.with_playback(|p| configure_playback(p, &settings, deaf));
    }

    fn with_capture(&mut self, f: impl FnOnce(&mut Capture)) {
        match &mut self.backend {
            Backend::Devices { input, .. } => {
                if let Some((_, capture)) = input {
                    f(capture);
                }
            }
            Backend::Virtual { capture, .. } => f(capture),
        }
    }

    fn with_playback(&mut self, f: impl FnOnce(&mut Playback)) {
        match &mut self.backend {
            Backend::Devices { output, .. } => {
                if let Some((_, playback)) = output {
                    f(playback);
                }
            }
            Backend::Virtual { playback, .. } => f(playback),
        }
    }

    fn wants_input(&self) -> bool {
        let closed = self.settings.close_mic_when_muted && self.self_mute;
        (self.transmitting && !closed) || self.mic_test || self.meter || self.recording
    }

    /// Sends what the capture produced: to the server while transmitting, to yourself while
    /// testing.
    fn captured(
        events: &dyn Fn(AudioEvent),
        transmitting: bool,
        mic_test: bool,
        datagram: Vec<u8>,
        loopback: &mut Vec<Vec<u8>>,
    ) {
        if mic_test {
            loopback.push(if transmitting {
                datagram.clone()
            } else {
                datagram
            });
            return;
        }
        if transmitting {
            events(AudioEvent::Packet(datagram));
        }
    }

    fn step_virtual(&mut self) {
        let now = self.now_ms();
        // What is recorded is not for the call.
        let (transmitting, mic_test) = (self.transmitting && !self.recording, self.mic_test);
        let Backend::Virtual {
            io,
            capture,
            playback,
            frame,
        } = &mut self.backend
        else {
            return;
        };
        let mut loopback = Vec::new();
        if self.transmitting || mic_test || self.meter || self.recording {
            io.read(frame);
            capture.push(frame.as_slice(), |d| {
                Self::captured(&*self.events, transmitting, mic_test, d, &mut loopback);
            });
        }
        for datagram in loopback {
            playback.push(MIC_TEST, datagram, now, 1.0);
        }
        io.write(playback.render_48k());
        self.report(now);
    }

    fn step_devices(&mut self) {
        let now = self.now_ms();
        self.ensure_devices();
        // What is recorded is not for the call.
        let (transmitting, mic_test) = (self.transmitting && !self.recording, self.mic_test);
        let Backend::Devices {
            input,
            output,
            input_buf,
            ..
        } = &mut self.backend
        else {
            return;
        };
        let mut loopback = Vec::new();
        if let Some((device, capture)) = input {
            let channels = device.stream.channels;
            loop {
                // Whole interleaved frames only, so the channels stay aligned between pops.
                let n = device.ring.occupied_len().min(input_buf.len());
                let n = n - n % channels;
                if n == 0 {
                    break;
                }
                let n = device.ring.pop_slice(&mut input_buf[..n]);
                capture.push(&input_buf[..n], |d| {
                    Self::captured(&*self.events, transmitting, mic_test, d, &mut loopback);
                });
            }
        }
        if let Some((device, playback)) = output {
            for datagram in loopback {
                playback.push(MIC_TEST, datagram, now, 1.0);
            }
            // Stereo samples: two per frame.
            let target = (device.stream.rate as f64 * OUTPUT_TARGET.as_secs_f64()) as usize * 2;
            while device.ring.occupied_len() < target {
                let samples = playback.render();
                device.ring.push_slice(samples);
            }
        }
        self.report(now);
    }

    /// Opens, closes and rebuilds device streams as needed.
    fn ensure_devices(&mut self) {
        let wants_input = self.wants_input();
        let mut wants_output =
            self.transmitting || self.mic_test || !self.pending_sounds.is_empty();
        let settings = self.settings.clone();
        let (bitrate, mute, deaf, ptt) = (self.bitrate, self.self_mute, self.self_deaf, self.ptt);
        let Backend::Devices {
            input,
            output,
            input_retry,
            output_retry,
            input_opening,
            output_opening,
            sequence,
            ..
        } = &mut self.backend
        else {
            return;
        };
        let events = &*self.events;
        let recorder = self.recorder.clone();

        // Input.
        if input
            .as_ref()
            .is_some_and(|(i, _)| i.stream.failed.load(Ordering::Relaxed))
        {
            *input = None;
            input_retry.reset();
        }
        // The device someone chose came back: use it again instead of the fallback.
        if self.device_check.elapsed() >= DEVICE_CHECK_EVERY {
            self.device_check = Instant::now();
            let wanted =
                |name: &Option<String>| name.clone().filter(|n| !n.is_empty() && n != "default");
            if let (Some(name), Some((device, _))) =
                (wanted(&settings.input_device), input.as_ref())
                && device.name() != name
                && devices::find(Some(&name), true).is_ok()
            {
                *input = None;
                input_retry.reset();
            }
            if let (Some(name), Some((device, _))) =
                (wanted(&settings.output_device), output.as_ref())
                && device.name() != name
                && devices::find(Some(&name), false).is_ok()
            {
                *output = None;
                output_retry.reset();
            }
        }
        if !wants_input {
            *input = None;
            input_opening.cancel();
            // Out of the call nothing is being retried: a new start may tell about it again.
            input_retry.reset();
        } else if input.is_none()
            && input_retry.due()
            && let Some(opened) =
                input_opening.poll(&mut self.opener, settings.input_device.as_deref(), true)
        {
            match opened {
                Ok((device, stands_in)) => {
                    if stands_in {
                        events(device_changed(true, &device));
                    }
                    let mut capture = Capture::new(
                        device.stream.rate,
                        device.stream.channels,
                        &settings,
                        bitrate,
                    )
                    .continuing(sequence.clone())
                    .recording_to(recorder);
                    capture.gate.muted = mute;
                    capture.gate.set_ptt(ptt);
                    *input = Some((device, capture));
                    if input_retry.reset() {
                        events(AudioEvent::DeviceRecovered { input: true });
                    }
                }
                Err(message) => report_failure(input_retry, true, message, events),
            }
        }

        // Output.
        if let Some((device, playback)) = output.as_ref() {
            if device.stream.failed.load(Ordering::Relaxed) {
                *output = None;
                output_retry.reset();
            } else if playback.is_active() {
                wants_output = true;
            }
        }
        if wants_output {
            self.output_idle_since = None;
        } else if output.is_some() {
            let since = *self.output_idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() < OUTPUT_IDLE {
                wants_output = true;
            } else {
                *output = None;
                self.output_idle_since = None;
            }
        }
        if !wants_output {
            output_opening.cancel();
        } else if output.is_none()
            && output_retry.due()
            && let Some(opened) =
                output_opening.poll(&mut self.opener, settings.output_device.as_deref(), false)
        {
            match opened {
                Ok((device, stands_in)) => {
                    if stands_in {
                        events(device_changed(false, &device));
                    }
                    let mut playback = Playback::new(device.stream.rate);
                    playback.loss = self.loss.clone();
                    configure_playback(&mut playback, &settings, deaf);
                    for (&participant, &volume) in &self.volumes {
                        playback.set_volume(participant, volume);
                    }
                    for sound in self.pending_sounds.drain(..) {
                        playback.play_sound(sound);
                    }
                    *output = Some((device, playback));
                    if output_retry.reset() {
                        events(AudioEvent::DeviceRecovered { input: false });
                    }
                }
                Err(message) => {
                    // Sounds are not worth keeping while no output exists.
                    self.pending_sounds.clear();
                    report_failure(output_retry, false, message, events);
                }
            }
        }
    }

    /// Speaking changes and the input level.
    fn report(&mut self, now: f64) {
        let (own, level, remote): (bool, f32, Vec<(u16, bool)>) = match &self.backend {
            Backend::Devices { input, output, .. } => (
                input.as_ref().is_some_and(|(_, c)| c.is_open()),
                input.as_ref().map_or(-100.0, |(_, c)| c.level_db()),
                output
                    .as_ref()
                    .map_or_else(Vec::new, |(_, p)| speaking(p, now)),
            ),
            Backend::Virtual {
                capture, playback, ..
            } => (
                capture.is_open(),
                capture.level_db(),
                speaking(playback, now),
            ),
        };
        let gate_open = own;
        let own = own && self.transmitting && !self.self_mute;
        let changes: Vec<(Option<u16>, bool)> = std::iter::once((None, own))
            .chain(remote.into_iter().map(|(p, s)| (Some(p), s)))
            .filter(|(p, s)| self.speaking.get(p).copied().unwrap_or(false) != *s)
            .collect();
        for (participant, speaking) in changes {
            self.speaking.insert(participant, speaking);
            (self.events)(AudioEvent::Speaking {
                participant,
                speaking,
            });
        }
        if (self.meter || self.recording) && self.last_level.elapsed() >= LEVEL_INTERVAL {
            self.last_level = Instant::now();
            (self.events)(AudioEvent::InputLevel {
                db: level,
                open: gate_open && !self.self_mute,
            });
        }
    }
}

fn speaking(playback: &Playback, now: f64) -> Vec<(u16, bool)> {
    playback
        .participants()
        .filter(|&p| p != MIC_TEST)
        .map(|p| (p, playback.speaking(p, now)))
        .collect()
}

fn configure_playback(playback: &mut Playback, settings: &AudioSettings, deaf: bool) {
    playback.output_volume = crate::volume_gain(settings.output_volume);
    playback.sounds_enabled = settings.sounds;
    playback.set_ducking(settings.ducking_db);
    playback.sounds_volume = settings.sounds_volume;
    playback.deafened = deaf;
}

/// Opens the named device; if that fails, the default one (reporting the change). The error is
/// the named device's.
fn open_with_fallback<T: Opened>(name: Option<&str>, input: bool) -> Answer<T> {
    let named = name.filter(|n| !n.is_empty() && *n != "default");
    let err = match devices::find(named, input).and_then(|d| T::open(&d)) {
        Ok(device) => return Ok((device, false)),
        Err(err) => err,
    };
    if named.is_some()
        && let Ok(device) = devices::find(None, input).and_then(|d| T::open(&d))
    {
        tracing::warn!("{err}; using the default device");
        return Ok((device, true));
    }
    Err(err)
}

fn device_changed(input: bool, device: &impl Opened) -> AudioEvent {
    let name = device.name().to_owned();
    AudioEvent::DeviceChanged { input, name }
}

/// A device could not be opened: logged and told once per streak of failures, then retried
/// quietly ([`retry_after`]).
fn report_failure(retry: &mut Retry, input: bool, message: String, events: &dyn Fn(AudioEvent)) {
    if retry.failed() {
        tracing::warn!("{message}");
        events(AudioEvent::DeviceError {
            input,
            problem: DeviceProblem::classify(&message),
            message,
        });
    } else {
        tracing::debug!("still failing: {message}");
    }
}

trait Opened: Sized {
    fn open(device: &cpal::Device) -> Result<Self, String>;
    fn name(&self) -> &str;
}

impl Opened for Input {
    fn open(device: &cpal::Device) -> Result<Self, String> {
        devices::open_input(device)
    }
    fn name(&self) -> &str {
        &self.stream.name
    }
}

impl Opened for Output {
    fn open(device: &cpal::Device) -> Result<Self, String> {
        devices::open_output(device)
    }
    fn name(&self) -> &str {
        &self.stream.name
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::dsp;

    #[test]
    fn a_failing_device_is_told_once_per_streak_and_retried_less_often() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let record = {
            let sent = sent.clone();
            move |event: AudioEvent| sent.lock().unwrap().push(event)
        };
        let mut retry = Retry::default();
        assert!(retry.due());
        for _ in 0..5 {
            report_failure(&mut retry, true, "access is denied".into(), &record);
        }
        let told: Vec<_> = sent.lock().unwrap().drain(..).collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(matches!(
            told[0],
            AudioEvent::DeviceError {
                input: true,
                problem: DeviceProblem::Blocked,
                ..
            }
        ));
        assert!(!retry.due(), "not again at once");
        assert_eq!(retry_after(retry.failures), Duration::from_secs(10));
        assert!(retry.reset(), "it had been failing");
        assert!(!retry.reset());
        report_failure(&mut retry, true, "access is denied".into(), &record);
        assert_eq!(sent.lock().unwrap().len(), 1, "a new streak is told again");
    }

    #[test]
    fn device_errors_read_as_reasons() {
        let cases = [
            (
                "cannot open the input: Access is denied. (0x80070005)",
                DeviceProblem::Blocked,
            ),
            (
                "cannot start the input: device is in use",
                DeviceProblem::InUse,
            ),
            ("no input device", DeviceProblem::Missing),
            ("input device \"USB Mic\" not found", DeviceProblem::Missing),
            ("unsupported sample format I24", DeviceProblem::Other),
        ];
        for (message, problem) in cases {
            assert_eq!(DeviceProblem::classify(message), problem, "{message}");
        }
    }

    /// A tone in, a recorder out.
    struct Loop {
        phase: usize,
        recorded: Arc<Mutex<Vec<f32>>>,
    }

    impl VirtualIo for Loop {
        fn read(&mut self, frame: &mut [f32; FRAME]) {
            for s in frame.iter_mut() {
                *s =
                    0.3 * (self.phase as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin();
                self.phase += 1;
            }
        }
        fn write(&mut self, frame: &[f32; FRAME]) {
            self.recorded.lock().unwrap().extend_from_slice(frame);
        }
    }

    fn settings() -> AudioSettings {
        AudioSettings {
            noise_suppression: false,
            ..AudioSettings::default()
        }
    }

    /// A voice message is recorded whatever the gate says, and a call going on hears none of it.
    #[test]
    fn a_recording_is_made_beside_a_call_that_does_not_hear_it() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let engine = {
            let events = events.clone();
            Engine::start(
                Io::Virtual(Box::new(Loop {
                    phase: 0,
                    recorded: Arc::default(),
                })),
                AudioSettings {
                    mode: crate::InputMode::PushToTalk,
                    ..settings()
                },
                move |e| events.lock().unwrap().push(e),
            )
        };
        engine.set_transmitting(true);
        engine.start_recording();
        engine.set_ptt(true);
        std::thread::sleep(Duration::from_millis(400));
        let recording = engine
            .finish_recording()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("something was recorded");
        assert!(recording.duration_ms >= 200, "{}", recording.duration_ms);
        assert!(recording.levels.iter().any(|l| *l > 100));
        {
            let events = events.lock().unwrap();
            assert!(!events.iter().any(|e| matches!(e, AudioEvent::Packet(_))));
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, AudioEvent::InputLevel { .. }))
            );
        }
        engine.start_recording();
        engine.cancel_recording();
        let nothing = engine.finish_recording();
        assert_eq!(nothing.recv_timeout(Duration::from_secs(5)), Ok(None));
    }

    /// The meter says whether the microphone would go through as the input mode decides: in
    /// push-to-talk a loud tone is not "open" until the key is held, even outside a call.
    #[test]
    fn the_meter_follows_push_to_talk() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let engine = {
            let events = events.clone();
            Engine::start(
                Io::Virtual(Box::new(Loop {
                    phase: 0,
                    recorded: Arc::new(Mutex::new(Vec::new())),
                })),
                AudioSettings {
                    mode: crate::InputMode::PushToTalk,
                    ptt_release_delay: Duration::ZERO,
                    ..settings()
                },
                move |e| events.lock().unwrap().push(e),
            )
        };
        let readings = |events: &Mutex<Vec<AudioEvent>>| -> Vec<(f32, bool)> {
            std::mem::take(&mut *events.lock().unwrap())
                .into_iter()
                .filter_map(|e| match e {
                    AudioEvent::InputLevel { db, open } => Some((db, open)),
                    _ => None,
                })
                .collect()
        };
        engine.set_level_meter(true);
        thread::sleep(Duration::from_millis(300));
        let released = readings(&events);
        assert!(
            released.iter().any(|(db, _)| *db > -20.0),
            "the tone is heard"
        );
        assert!(
            released.iter().all(|(_, open)| !open),
            "but not open: {released:?}"
        );

        engine.set_ptt(true);
        thread::sleep(Duration::from_millis(100));
        readings(&events);
        thread::sleep(Duration::from_millis(200));
        let held = readings(&events);
        assert!(
            !held.is_empty() && held.iter().all(|(_, open)| *open),
            "{held:?}"
        );
    }

    #[test]
    fn virtual_engine_sends_receives_and_reports() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let engine = {
            let events = events.clone();
            Engine::start(
                Io::Virtual(Box::new(Loop {
                    phase: 0,
                    recorded: recorded.clone(),
                })),
                settings(),
                move |e| events.lock().unwrap().push(e),
            )
        };
        engine.set_transmitting(true);
        engine.set_level_meter(true);
        thread::sleep(Duration::from_millis(500));
        let packets: Vec<Vec<u8>> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                AudioEvent::Packet(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert!(packets.len() >= 15, "{}", packets.len());
        {
            let events = events.lock().unwrap();
            assert!(events.contains(&AudioEvent::Speaking {
                participant: None,
                speaking: true
            }));
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, AudioEvent::InputLevel { db, open: true } if *db > -20.0))
            );
        }

        // Feed the packets back as participant 3, paced like the network: they are played and
        // 3 is speaking.
        let before = recorded.lock().unwrap().len();
        for p in &packets {
            engine.receive(3, p.clone());
            thread::sleep(TICK);
        }
        let out = recorded.lock().unwrap()[before..].to_vec();
        assert!(dsp::rms(&out[out.len() / 2..]) > 0.1, "{}", dsp::rms(&out));
        assert!(events.lock().unwrap().contains(&AudioEvent::Speaking {
            participant: Some(3),
            speaking: true
        }));

        // Muted: no more packets.
        engine.set_self_mute(true);
        thread::sleep(Duration::from_millis(100));
        let count = |events: &[AudioEvent]| {
            events
                .iter()
                .filter(|e| matches!(e, AudioEvent::Packet(_)))
                .count()
        };
        let before = count(&events.lock().unwrap());
        thread::sleep(Duration::from_millis(200));
        assert_eq!(count(&events.lock().unwrap()), before);
        drop(engine);
    }

    #[test]
    fn mic_test_plays_yourself_back() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let engine = Engine::start(
            Io::Virtual(Box::new(Loop {
                phase: 0,
                recorded: recorded.clone(),
            })),
            settings(),
            |_| {},
        );
        engine.set_mic_test(true);
        thread::sleep(Duration::from_millis(500));
        let out = recorded.lock().unwrap().clone();
        assert!(dsp::rms(&out[out.len() / 2..]) > 0.1);
    }

    struct Slow;

    impl Opened for Slow {
        fn open(_: &cpal::Device) -> Result<Self, String> {
            Ok(Slow)
        }
        fn name(&self) -> &str {
            "slow"
        }
    }

    /// A device that takes its time holds nothing up, and one nobody wants any more is closed.
    #[test]
    fn devices_open_beside_the_engine() {
        let mut opener = Opener::default();
        let (go, wait) = mpsc::channel::<()>();
        let blocked = Box::new(move || {
            let _ = wait.recv();
        });
        opener.run(blocked).unwrap();
        let mut opening = Opening::<Slow>(None);
        let begin = Instant::now();
        assert!(
            opening
                .poll(&mut opener, Some("no such device"), true)
                .is_none()
        );
        assert!(
            opening
                .poll(&mut opener, Some("no such device"), true)
                .is_none()
        );
        assert!(begin.elapsed() < Duration::from_millis(500));
        go.send(()).unwrap();
        let answer = loop {
            if let Some(answer) = opening.poll(&mut opener, None, true) {
                break answer;
            }
            assert!(begin.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        };
        // With a sound card the default device stands in; without one there is an error.
        assert!(answer.is_err() || answer.is_ok_and(|(_, stands_in)| stands_in));
        assert!(opening.0.is_none());
    }
}
