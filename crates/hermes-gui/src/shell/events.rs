//! What happens to the shell from outside: the core's events, links from other
//! instances, clocks, and the window coming and going.

use super::*;
use hermes_client_core::proto::voice::VideoSource;

impl Shell {
    /// Hands the core's events to the UI thread, all that have queued up at once.
    pub(super) fn start_event_pump(&self, mut events: CoreEvents, cx: &mut Context<Self>) {
        let handle = self.window;
        cx.spawn(async move |this, cx| {
            while let Some(first) = events.recv().await {
                let mut batch = vec![first];
                while let Some(next) = events.try_recv() {
                    batch.push(next);
                }
                let result = cx.update_window(handle, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        let _phase = watchdog::in_update();
                        watchdog::beat();
                        // The microphone level comes 50 times a second: the meter's own timer
                        // decides when it is worth a redraw.
                        let redraw = batch
                            .iter()
                            .any(|e| !matches!(e, CoreEvent::InputLevel { .. }));
                        for event in batch {
                            this.on_core(event, window, cx);
                        }
                        if redraw {
                            cx.notify();
                        }
                    })
                });
                if !matches!(result, Ok(Ok(()))) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Links forwarded by later launches (section 15.7).
    pub(super) fn start_link_listener(&self, endpoint: Endpoint, cx: &mut Context<Self>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        self.runtime.spawn(async move {
            if let Err(err) = single_instance::serve(endpoint, tx).await {
                tracing::warn!("not receiving links from later launches: {err}");
            }
        });
        let handle = self.window;
        cx.spawn(async move |this, cx| {
            while let Some(line) = rx.recv().await {
                let (link, token) = single_instance::split(&line);
                let (link, token) = (link.to_owned(), token.map(str::to_owned));
                let _ = cx.update_window(handle, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        tracing::info!(
                            "another launch handed over {}",
                            if link.is_empty() { "nothing" } else { "a link" }
                        );
                        // Also out of the tray: a second launch means "show me".
                        this.show_window(window, cx);
                        if let Some(token) = &token {
                            crate::desktop::window::activate_with(window, token);
                        }
                        if !link.is_empty() {
                            this.open_link(link, window, cx);
                        }
                        cx.notify();
                    })
                });
            }
        })
        .detach();
    }

    /// Runs `tick` every `period` for as long as the window lives.
    pub fn every(
        &self,
        period: Duration,
        tick: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(period).await;
                if this.update(cx, |this, cx| tick(this, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Redraws once a second during a call, for the time on the voice channel's row, and while an
    /// instance has just lost its connection, so the connection icon and the chat's banner change
    /// once the outage has lasted long enough to show.
    pub(super) fn start_call_clock(&self, cx: &mut Context<Self>) {
        self.every(
            Duration::from_secs(1),
            |this, cx| {
                let just_lost = this.core.instance_ids().iter().any(|inst| {
                    this.core
                        .down_for(inst)
                        .is_some_and(|d| d <= crate::sidebar::BANNER_AFTER + Duration::from_secs(1))
                });
                let counting = this.slow_mode_drawn.take();
                if this.core.voice_channel().is_some() || just_lost || counting {
                    cx.notify();
                }
            },
            cx,
        );
    }

    /// Redraws a few times a second while a stand-in for an unreadable message is on screen, so
    /// its characters change; not in the background or with reduced motion.
    pub(super) fn start_scramble_clock(&self, cx: &mut Context<Self>) {
        self.every(
            crate::channel::SCRAMBLE_TICK,
            |this, cx| {
                if this.scramble_drawn.take()
                    && this.focused
                    && this.config.buffer.animate_stand_ins
                    && !cx.reduce_motion()
                {
                    cx.notify();
                }
            },
            cx,
        );
    }

    /// Tells the freeze watchdog the UI thread runs, also while nothing happens.
    pub(super) fn start_heartbeat(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor().timer(watchdog::BEAT_EVERY).await;
                watchdog::beat();
            }
        })
        .detach();
    }

    pub(super) fn on_core(
        &mut self,
        event: CoreEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CoreEvent::ConfigReloaded { warnings } => {
                self.apply_config(cx);
                self.reload_theme(cx);
                if let Some(warning) = warnings.into_iter().next() {
                    self.warn(format!("config: {warning}"), cx);
                }
            }
            CoreEvent::Error(text) => self.error(text, cx),
            CoreEvent::Info(text) => self.info(text, cx),
            CoreEvent::Notification { inst, notification } => {
                self.notify(inst, notification, window, cx);
            }
            CoreEvent::NewMessage { inst, message } => self.plugins_hear(&inst, &message, cx),
            CoreEvent::IncomingCall {
                inst,
                channel,
                caller,
            } => self.incoming_call(inst, channel, caller, cx),
            CoreEvent::CallRingStopped { inst, channel } => self.call_ring_stopped(&inst, channel),
            CoreEvent::CallDeclined { inst, user, .. } => self.call_declined(&inst, user, cx),
            CoreEvent::KeyframeRequested {
                source,
                low,
                recovery,
            } => match source {
                VideoSource::Screen => {
                    if let Some(capture) = &self.capture {
                        capture.request_keyframe(low, recovery);
                    }
                }
                VideoSource::Camera => {
                    if let Some(camera) = &self.camera {
                        camera.request_keyframe(low);
                    }
                }
            },
            CoreEvent::VoiceStatus(_) => self.update_tray_voice(),
            // One closable notice when the trouble starts; the buttons show it while it lasts.
            CoreEvent::DeviceIssue { input, issue } => {
                self.device_marks_hidden[usize::from(input)] = false;
                match issue {
                    Some(issue) => self.error(issue.reason(input), cx),
                    None if input => self.info("The microphone works again", cx),
                    None => self.info("The speakers work again", cx),
                }
            }
            CoreEvent::InputLevel { db, open } => {
                self.input_level = db;
                self.input_open = open;
                self.diagnostics_heard(db);
                if self.voice_message_heard(db, cx) {
                    cx.notify();
                }
                return;
            }
            CoreEvent::StoreChanged { inst, what } => {
                let people_changed = matches!(
                    what,
                    Changed::All
                        | Changed::Me
                        | Changed::Spaces
                        | Changed::Space(_)
                        | Changed::Members(_)
                        | Changed::Users
                );
                if people_changed || matches!(what, Changed::Channel(_) | Changed::Dms) {
                    self.markup_cache.borrow_mut().clear();
                }
                // Per channel: who can see it changes with its permissions too.
                if people_changed || matches!(what, Changed::Presence(_) | Changed::Channel(_)) {
                    self.member_groups_cache.borrow_mut().clear();
                }
                // Roles and owners come with the server or its members.
                if people_changed {
                    self.check_space_settings(cx);
                }
                match what {
                    Changed::Messages(channel) => self.messages_changed(&inst, channel, cx),
                    Changed::All => {
                        if !self.gateways_ready.contains(&inst)
                            && self
                                .core
                                .store()
                                .instance(&inst)
                                .is_some_and(|s| s.me.is_some())
                        {
                            let elapsed_ms = self.launched.elapsed().as_millis();
                            if self.gateways_ready.is_empty() {
                                tracing::info!(elapsed_ms, "authenticated gateway ready");
                            }
                            tracing::info!(elapsed_ms, %inst, "gateway ready");
                            self.gateways_ready.insert(inst.clone());
                        }
                        self.everything_changed(&inst, window, cx);
                        if self.restore.as_ref().is_some_and(|(i, _)| *i == inst)
                            && let Some((inst, channel)) = self.restore.take()
                        {
                            self.select(inst, channel, window, cx);
                        }
                    }
                    Changed::Spaces | Changed::Dms | Changed::Channel(_) => {
                        self.check_page_exists(window, cx);
                    }
                    // Someone changed their profile: ask again the next time a card opens.
                    Changed::Users => self.profile_cache.retain(|(i, _), _| *i != inst),
                    _ => {}
                }
            }
            // The views read the store directly; the other events only trigger a redraw.
            CoreEvent::InstanceStatus { .. } | CoreEvent::ScreenShares => {}
            CoreEvent::Speaking { inst, user, .. } => {
                let me = self.core.store().instance(&inst).and_then(|s| s.me_id());
                if me == Some(user) {
                    self.last_spoke = std::time::Instant::now();
                }
            }
        }
        self.sync_screens(window);
        self.update_badge();
    }

    pub(super) fn window_activation(&mut self, active: bool, cx: &mut Context<Self>) {
        self.focused = active;
        self.core.set_app_focused(self.any_window_focused());
        if !active {
            self.ptt_focus_lost(cx);
        }
        if active {
            self.mark_open_read(cx);
        } else {
            // What was just read reaches the server before the app may be closed.
            let core = self.core.clone();
            self.runtime
                .spawn(async move { core.flush_read_marks().await });
        }
        cx.notify();
    }

    /// A new `ready`: the messages of the open chats were dropped, so they load again.
    pub(crate) fn everything_changed(
        &mut self,
        inst: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Signed out: nothing of the account is left to show.
        if self.core.store().instance(inst).is_none() {
            self.leave_instance(inst, cx);
            return;
        }
        self.check_page_exists(window, cx);
        // The main chat, the thread beside it and chats in windows of their own. Who writes
        // somewhere goes on writing there.
        for key in self.shown_chats() {
            if key.0 == inst {
                self.chat_view(&key, window, cx);
                self.load_chat(key, cx);
            }
        }
    }

    /// Leaves a channel or space that is gone (deleted, or I left it).
    pub(super) fn check_page_exists(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.core.store();
        let selected_gone = match &self.selected {
            Selected::Home => false,
            Selected::Space(inst, space) => store
                .instance(inst)
                .is_some_and(|s| s.me.is_some() && !s.spaces.contains_key(space)),
        };
        let page_gone = match &self.page {
            Page::Friends | Page::Results(_) => false,
            Page::Chat(inst, channel) | Page::Voice(inst, channel) => store
                .instance(inst)
                .is_some_and(|s| s.me.is_some() && s.channel(*channel).is_none()),
        };
        drop(store);
        if selected_gone {
            self.selected = Selected::Home;
        }
        // A deleted channel: back to the one open before it in its server (a voice channel's
        // room, without joining it).
        if page_gone
            && !selected_gone
            && let Selected::Space(inst, space) = self.selected.clone()
            && let Some(channel) = self.fallback_channel(&inst, space)
        {
            self.select(inst, channel, window, cx);
            return;
        }
        if page_gone || selected_gone {
            self.open_friends(cx);
        }
    }

    /// What a server opens: its latest channel that still exists, else its first text channel.
    pub(super) fn fallback_channel(&self, inst: &InstanceId, space: Id) -> Option<Id> {
        let store = self.core.store();
        let s = store.instance(inst)?;
        self.recent_channels
            .get(&(inst.clone(), space))
            .and_then(|recent| {
                recent
                    .iter()
                    .rev()
                    .copied()
                    .find(|c| s.channel(*c).is_some())
            })
            .or_else(|| {
                hermes_client_core::view::channel_tree(s, space)
                    .into_iter()
                    .find(|c| c.kind == ChannelKind::Text)
                    .map(|c| c.id)
            })
    }
}
