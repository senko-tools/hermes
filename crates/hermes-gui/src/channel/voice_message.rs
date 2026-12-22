//! Voice messages: recording in the message box, and what becomes of the recording.

use std::time::{Duration, Instant};

use hermes_client_core::audio::{MAX_RECORDING_MS, Recording};
use hermes_client_core::secure::FileInfo;

use super::*;
use crate::media::clock;

/// Shorter than this it was a slip of the finger.
const MIN_MS: u64 = 500;
/// How often the bar takes a new level and is drawn.
const DRAW_EVERY: Duration = Duration::from_millis(100);
/// How many levels the bar keeps: more than fit.
const BARS: usize = 160;

/// A voice message being recorded.
pub struct VoiceMessage {
    pub key: ChannelKey,
    /// When the microphone gave its first sound.
    started: Option<Instant>,
    drawn: Instant,
    /// The loudest since the bar was last drawn, 0 to 1.
    peak: f32,
    levels: std::collections::VecDeque<f32>,
}

impl VoiceMessage {
    fn elapsed_ms(&self) -> u64 {
        self.started.map_or(0, |s| s.elapsed().as_millis() as u64)
    }
}

/// What happens to a file once it is uploaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// It waits in the message box.
    Attach,
    /// It goes out as a message of its own.
    Send { reply_to: Option<Id> },
}

impl Shell {
    pub(super) fn start_voice_message(&mut self, key: ChannelKey, cx: &mut Context<Self>) {
        // One at a time: what was being recorded elsewhere is kept there.
        self.finish_voice_message(After::Attach, cx);
        self.core.start_voice_message();
        self.voice_message = Some(VoiceMessage {
            key,
            started: None,
            drawn: Instant::now(),
            peak: 0.,
            levels: Default::default(),
        });
        // Enter sends and Escape cancels while the message box has the keyboard.
        self.focus_composer = true;
        cx.notify();
    }

    pub fn cancel_voice_message(&mut self, cx: &mut Context<Self>) {
        if self.voice_message.take().is_some() {
            self.core.cancel_voice_message();
            self.focus_composer = true;
            cx.notify();
        }
    }

    /// Sends the recording, replying to what the message box replies to.
    pub fn send_voice_message(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.voice_message.as_ref().map(|v| v.key.clone()) else {
            return;
        };
        let view = self.chats.get_mut(&key);
        let reply_to = view.and_then(|v| v.reply_to.take());
        self.finish_voice_message(After::Send { reply_to }, cx);
    }

    pub fn finish_voice_message(&mut self, after: After, cx: &mut Context<Self>) {
        let Some(voice) = self.voice_message.take() else {
            return;
        };
        self.focus_composer = true;
        self.next_upload += 1;
        let dir = crate::open::paste_dir().join(format!(
            "voice-{}-{}",
            std::process::id(),
            self.next_upload
        ));
        let core = self.core.clone();
        let recording = core.finish_voice_message();
        self.run(
            cx,
            async move {
                let Some(recording) = recording.await else {
                    return Err("The microphone gave no sound, so nothing was recorded.".into());
                };
                if recording.duration_ms < MIN_MS {
                    return Err("That was too short for a voice message.".to_owned());
                }
                let info = info(&recording);
                let path = dir.join(hermes_client_core::files::VOICE_MESSAGE);
                let written = path.clone();
                tokio::task::spawn_blocking(move || {
                    std::fs::create_dir_all(&dir)?;
                    std::fs::write(&written, &recording.ogg)
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("could not keep the voice message: {e}"))?;
                Ok((path, info))
            },
            move |this, saved, _, cx| match saved {
                Ok((path, info)) => {
                    let file = NewUpload {
                        path,
                        name: None,
                        info: Some(info),
                        after,
                        temporary: true,
                    };
                    this.upload_file(&voice.key, file, cx);
                }
                Err(why) => this.info(why, cx),
            },
        );
        cx.notify();
    }

    /// The microphone's level, 50 times a second. `true` when the bar has to be drawn again.
    pub fn voice_message_heard(&mut self, db: f32, cx: &mut Context<Self>) -> bool {
        let Some(voice) = self.voice_message.as_mut() else {
            return false;
        };
        voice.started.get_or_insert_with(Instant::now);
        voice.peak = voice.peak.max(((db + 45.) / 42.).clamp(0., 1.));
        let due = voice.drawn.elapsed() >= DRAW_EVERY;
        if due {
            voice.drawn = Instant::now();
            let peak = std::mem::take(&mut voice.peak);
            voice.levels.push_back(peak);
            if voice.levels.len() > BARS {
                voice.levels.pop_front();
            }
        }
        // The microphone does not stay open for a chat that is out of sight, nor for ever. What
        // was said waits in its message box.
        let (full, key) = (voice.elapsed_ms() >= MAX_RECORDING_MS, voice.key.clone());
        if full || !self.shown_chats().contains(&key) {
            self.finish_voice_message(After::Attach, cx);
        }
        due
    }

    /// The message box while a voice message is recorded.
    pub(super) fn render_voice_message(
        &self,
        voice: &VoiceMessage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let in_call = self.core.voice_channel().is_some();
        let time = match voice.started {
            Some(_) => clock(voice.elapsed_ms()),
            None => "Opening the microphone…".to_owned(),
        };
        let bars = voice.levels.iter().map(|level| {
            div()
                .flex_shrink_0()
                .w(px(3.))
                .h(px(3. + 21. * level))
                .rounded(px(1.5))
                .bg(theme::accent())
        });
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(36.))
            .child(
                crate::ui::tip_button(self, "voice-message-cancel", assets::CLOSE, "Cancel", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_voice_message(cx))),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(10.))
                    .rounded_full()
                    .bg(theme::danger()),
            )
            .child(div().flex_shrink_0().child(time))
            .when(in_call, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child("The call doesn't hear this"),
                )
            })
            .child(
                // The newest is at the right; older ones run out at the left.
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(24.))
                    .items_center()
                    .justify_end()
                    .gap(px(2.))
                    .overflow_hidden()
                    .children(bars),
            )
            .child(
                crate::ui::tip_button(
                    self,
                    "voice-message-attach",
                    assets::ATTACH,
                    "Stop and add it to the message",
                    cx,
                )
                .on_click(
                    cx.listener(|this, _, _, cx| this.finish_voice_message(After::Attach, cx)),
                ),
            )
            .child(
                crate::ui::tip_button(self, "voice-message-send", assets::SEND, "Send", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.send_voice_message(cx))),
            )
            .into_any_element()
    }
}

/// What goes along with the file, known without measuring it.
fn info(recording: &Recording) -> FileInfo {
    FileInfo {
        waveform: Some(crate::media::waveform::resample(
            &recording.levels,
            crate::media::waveform::BARS,
        )),
        duration_ms: Some(recording.duration_ms),
        ..FileInfo::default()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hermes_client_core::audio;

    use super::*;
    use crate::media::{ffmpeg, serve, waveform};

    /// A tone in, nothing out.
    struct Tone(usize);

    impl audio::VirtualIo for Tone {
        fn read(&mut self, frame: &mut [f32; audio::FRAME]) {
            for s in frame.iter_mut() {
                *s = 0.3 * (self.0 as f32 * 2. * std::f32::consts::PI * 440. / 48_000.).sin();
                self.0 += 1;
            }
        }
        fn write(&mut self, _: &[f32; audio::FRAME]) {}
    }

    /// What is recorded plays in FFmpeg, lasts as long as it says, and arrives with its levels.
    #[test]
    fn a_recording_is_a_sound_ffmpeg_plays() {
        if ffmpeg::version().is_err() {
            eprintln!("FFmpeg is not installed: skipped");
            return;
        }
        let settings = audio::AudioSettings {
            noise_suppression: false,
            ..Default::default()
        };
        let engine = audio::Engine::start(audio::Io::Virtual(Box::new(Tone(0))), settings, |_| {});
        engine.start_recording();
        std::thread::sleep(Duration::from_millis(1200));
        let done = engine.finish_recording();
        let recording = done.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        let info = info(&recording);
        assert_eq!(info.waveform.as_ref().unwrap().len(), waveform::BARS);
        assert!(info.waveform.unwrap().iter().any(|l| *l > 100));

        let length = recording.duration_ms;
        let served = serve::serve(serve::Source::Memory(Arc::new(recording.ogg))).unwrap();
        let probe = ffmpeg::probe(&served.url).unwrap();
        assert!(probe.audio && probe.video.is_none());
        assert!(
            probe.duration_ms.abs_diff(length) <= 20,
            "{probe:?} {length}"
        );
        // Decoded, it is loud from start to end.
        let wave = std::sync::Mutex::new(waveform::Waveform::default());
        waveform::measure(&served.url, length, &wave, &Default::default()).unwrap();
        let wave = wave.into_inner().unwrap();
        assert!(wave.bars[5..40].iter().all(|b| *b > 0.4), "{:?}", wave.bars);
    }
}
