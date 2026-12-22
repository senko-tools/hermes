//! Going places: friends, a server, a channel, and the window title that follows.

use super::*;

/// How many recently open channels each server remembers.
pub(super) const RECENT_CHANNELS: usize = 10;

/// `page | space`, or the page alone.
pub(super) fn title_parts(page: &str, space: Option<&str>) -> String {
    match space {
        Some(space) if !space.is_empty() => format!("{page} | {space}"),
        _ => page.to_owned(),
    }
}

impl Shell {
    pub fn open_friends(&mut self, cx: &mut Context<Self>) {
        self.selected = Selected::Home;
        self.page = Page::Friends;
        self.update_visible_channels();
        cx.notify();
    }

    /// Selects a space on the rail and opens the channel last open in it, else its first text
    /// channel.
    pub fn select_space(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = Selected::Space(inst.clone(), space);
        if let Some(channel) = self.fallback_channel(&inst, space) {
            self.select(inst, channel, window, cx);
        }
        cx.notify();
    }

    /// Opens a channel: a voice channel's voice room, otherwise its chat. The rail and sidebar
    /// follow what was opened (a notification, a call, a link).
    pub fn select(
        &mut self,
        inst: InstanceId,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (kind, space) = {
            let store = self.core.store();
            let s = store.instance(&inst);
            (
                s.and_then(|s| s.channel(channel)).map(|c| c.kind),
                s.and_then(|s| s.space_of(channel)),
            )
        };
        if kind == Some(ChannelKind::Thread) {
            self.show_thread(inst, channel, window, cx);
            return;
        }
        self.selected = match space {
            Some(space) => {
                let recent = self
                    .recent_channels
                    .entry((inst.clone(), space))
                    .or_default();
                recent.retain(|c| *c != channel);
                recent.push(channel);
                if recent.len() > RECENT_CHANNELS {
                    recent.remove(0);
                }
                Selected::Space(inst.clone(), space)
            }
            None => Selected::Home,
        };
        if kind == Some(ChannelKind::Voice) {
            self.page = Page::Voice(inst, channel);
            self.update_visible_channels();
            cx.notify();
            return;
        }
        self.open_chat(inst, channel, window, cx);
    }

    /// Tells the core which channel shows, for notifications and read marks.
    pub fn update_visible_channels(&self) {
        self.core.set_visible_channels(self.shown_chats());
    }

    /// The channel whose chat is open.
    pub fn open_channel(&self) -> Option<ChannelKey> {
        match &self.page {
            Page::Chat(inst, channel) => Some((inst.clone(), *channel)),
            _ => None,
        }
    }

    /// The window's title: the page, then its space, like `general | Maidenless - Hermes`.
    pub fn page_title(&self) -> String {
        let store = self.core.store();
        let place = if let Some((inst, space)) = &self.open_space_page {
            let name = store
                .instance(inst)
                .and_then(|s| s.spaces.get(space))
                .map_or("", |s| s.space.name.as_str());
            title_parts("Server settings", Some(name))
        } else if self.settings.is_some() {
            "Settings".to_owned()
        } else {
            match &self.page {
                Page::Friends => "Friends".to_owned(),
                Page::Results(Key::Search(..) | Key::SearchAll) => "Search".to_owned(),
                Page::Results(Key::Mentions) => "Mentions".to_owned(),
                Page::Results(Key::Saved) => "Saved messages".to_owned(),
                Page::Results(Key::Pins(..)) => "Pinned messages".to_owned(),
                Page::Results(Key::Threads(..)) => "Threads".to_owned(),
                Page::Chat(inst, channel) | Page::Voice(inst, channel) => store
                    .instance(inst)
                    .and_then(|s| {
                        let c = s.channel(*channel)?;
                        let space = s
                            .space_of(*channel)
                            .and_then(|id| s.spaces.get(&id))
                            .map(|st| st.space.name.as_str());
                        Some(match space {
                            Some(space) => {
                                title_parts(c.name.as_deref().unwrap_or(""), Some(space))
                            }
                            None => hermes_client_core::view::channel_title(s, c),
                        })
                    })
                    .unwrap_or_default(),
            }
        };
        // "Hermes Dev" for local builds, so their windows are told apart (#68).
        let app = hermes_client_core::profile::PROFILE.title;
        if place.is_empty() {
            app.to_owned()
        } else {
            format!("{place} - {app}")
        }
    }

    /// The main panel for `page`.
    pub(super) fn render_page(&mut self, page: Page, cx: &mut Context<Self>) -> AnyElement {
        match page {
            Page::Friends if self.core.instance_ids().is_empty() => {
                self.render_welcome(cx).into_any_element()
            }
            Page::Friends => self.render_friends(cx).into_any_element(),
            Page::Chat(inst, channel) if self.chat_in_window(&(inst.clone(), channel)) => {
                self.render_chat_elsewhere(&(inst, channel), cx)
            }
            Page::Chat(inst, channel) => self.render_chat(inst, channel, cx).into_any_element(),
            Page::Voice(inst, channel) if self.call_in_window(&(inst.clone(), channel)) => {
                self.render_call_elsewhere(cx)
            }
            Page::Voice(inst, channel) => self.render_voice(inst, channel, cx).into_any_element(),
            Page::Results(key) => self.render_results(key, cx).into_any_element(),
        }
    }

    /// What `page` shows under it, outside its fade (see `FooterKind`).
    pub(super) fn render_footer(
        &mut self,
        page: &Page,
        cx: &mut Context<Self>,
    ) -> Option<(FooterKind, AnyElement)> {
        match page {
            Page::Chat(inst, channel) if !self.chat_in_window(&(inst.clone(), *channel)) => {
                self.render_chat_footer(inst.clone(), *channel, cx)
            }
            _ => None,
        }
    }

    /// When the page changed since the last frame, the old one fades out under the new one
    /// fading in, for `theme::fade()`. A voice page is never drawn twice (it holds share video), and
    /// result pages share one search field, so those only fade in.
    pub(super) fn note_page_change(&mut self, cx: &mut Context<Self>) {
        if self.shown_page.as_ref() == Some(&self.page) {
            return;
        }
        let Some(previous) = self.shown_page.replace(self.page.clone()) else {
            return;
        };
        let voice = |p: &Page| matches!(p, Page::Voice(..));
        let both_results = matches!(
            (&previous, &self.page),
            (Page::Results(_), Page::Results(_))
        );
        if voice(&previous) || voice(&self.page) || both_results {
            self.leaving = None;
            return;
        }
        self.page_serial += 1;
        let serial = self.page_serial;
        self.leaving = Some((previous, serial));
        // Gone once faded, so nothing invisible is left under the mouse.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(theme::page_out() + std::time::Duration::from_millis(20))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.leaving.as_ref().is_some_and(|(_, s)| *s == serial) {
                    this.leaving = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
