//! Messages by keyboard: Shift+Tab (or the `messages` key) goes from the message box into them,
//! the arrows walk, and one key answers, edits, reacts or opens the menu.

use gpui_kit::Keystroke;

use super::*;

/// How many messages Page Up and Page Down go.
const PAGE: isize = 10;

/// Where to go from `at` among `ids` (oldest first), `by` messages down. `None` past the newest:
/// back to the message box. From nowhere (or a message that is gone), the newest.
fn step(ids: &[Id], at: Option<Id>, by: isize) -> Option<Id> {
    let last = ids.len().checked_sub(1)?;
    let Some(now) = at.and_then(|at| ids.iter().position(|id| *id == at)) else {
        return ids.last().copied();
    };
    if now == last && by > 0 {
        return None;
    }
    let to = now.saturating_add_signed(by).min(last);
    Some(ids[to])
}

impl Shell {
    /// The chat whose messages have the keyboard.
    fn walked_chat(&self, window: &Window) -> Option<ChannelKey> {
        self.chats
            .iter()
            .find(|(_, view)| view.walk.is_focused(window))
            .map(|(key, _)| key.clone())
    }

    /// Gives the open chat's messages the keyboard, at the newest one on screen.
    pub fn enter_messages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active_chat() else {
            return;
        };
        let Some(view) = self.chats.get_mut(&key) else {
            return;
        };
        let end = match view.list.is_following_tail() {
            true => view.rows.len(),
            false => view.shown_end.min(view.rows.len()),
        };
        let shown = view.rows[..end].iter().rev().find_map(|row| match row {
            Row::Message(m) => Some(m.id),
            _ => None,
        });
        let Some(id) = shown.or_else(|| step(&view.message_ids(), None, 0)) else {
            return;
        };
        view.walk.focus(window, cx);
        self.walk_to(&key, id, cx);
    }

    /// Puts the frame around `id` and brings it on screen.
    fn walk_to(&mut self, key: &ChannelKey, id: Id, cx: &mut Context<Self>) {
        let Some(view) = self.chats.get_mut(key) else {
            return;
        };
        if view.walked != Some(id) {
            view.walked_at.set(None);
        }
        view.walked = Some(id);
        view.palette = view.palette.filter(|open| *open == id);
        if let Some(ix) = (view.rows.iter()).position(|r| r.key() == RowKey::Message(id)) {
            if view.list.is_following_tail() {
                // All of them have been on screen: nothing below is new.
                view.shown_end = view.rows.len();
            }
            if ix + 1 == view.rows.len() {
                // The newest: new ones keep coming into view.
                view.list.scroll_to_end();
            } else {
                view.list.pause_following_tail();
                view.list.scroll_to_reveal_item(ix);
            }
            if ix <= LOAD_OLDER_WITHIN && !view.loading_older {
                self.load_older(key, cx);
            }
        }
        cx.notify();
    }

    fn leave_messages(&mut self, key: &ChannelKey, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.chats.get_mut(key) {
            view.walked = None;
            view.palette = None;
            view.input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Whether `action` is in the menu of `target` now.
    fn menu_has(&self, target: &Target, action: Action) -> bool {
        self.entries_of(target)
            .iter()
            .flatten()
            .any(|entry| entry.action == action)
    }

    /// A key while the messages have the keyboard. `false`: not one of theirs.
    pub fn walk_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(key) = self.walked_chat(window) else {
            return false;
        };
        let m = keystroke.modifiers;
        let name = keystroke.key.as_str();
        let walked = self.chats.get(&key).and_then(|v| v.walked);
        // Shift+Tab goes on to the buttons and lists before the chat.
        if name == "tab" && m.shift {
            return false;
        }
        if m.control || m.alt || m.platform {
            if name == "c"
                && m.control
                && !m.alt
                && !m.shift
                && let Some(id) = walked
            {
                let target = Target::Message(key.0, key.1, id);
                self.run_action(target, Action::CopyText, window, cx);
                return true;
            }
            return false;
        }
        let ids = self
            .chats
            .get(&key)
            .map(ChatView::message_ids)
            .unwrap_or_default();
        let palette = self.chats.get(&key).and_then(|v| v.palette);
        if palette.is_some() && self.palette_key(&key, name, window, cx) {
            return true;
        }
        let by = match name {
            "up" => -1,
            "down" => 1,
            "pageup" => -PAGE,
            "pagedown" => PAGE,
            "home" => -(ids.len() as isize),
            "end" => ids.len() as isize,
            _ => 0,
        };
        if by != 0 {
            match step(&ids, walked, by) {
                Some(id) => self.walk_to(&key, id, cx),
                None => self.leave_messages(&key, window, cx),
            }
            return true;
        }
        if matches!(name, "escape" | "tab") {
            self.leave_messages(&key, window, cx);
            return true;
        }
        let Some(id) = walked else {
            return true;
        };
        let target = Target::Message(key.0.clone(), key.1, id);
        let action = match name {
            "enter" | "menu" | "space" => None,
            "f10" if m.shift => None,
            "r" => Some(Action::Reply),
            "e" => Some(Action::Edit),
            "a" | "+" => Some(Action::AddReaction),
            _ => return true,
        };
        let Some(action) = action else {
            let row = self.chats.get(&key).and_then(|view| view.walked_at.get());
            if let Some(row) = row {
                let at = row.origin + gpui_kit::point(px(GUTTER), px(20.));
                self.open_menu(target, at, window, cx);
            }
            return true;
        };
        if self.menu_has(&target, action) {
            if action != Action::AddReaction
                && let Some(view) = self.chats.get_mut(&key)
            {
                view.walked = None;
            }
            self.run_action(target, action, window, cx);
        }
        cx.notify();
        true
    }

    /// While the reactions are open over the message: 1 to 9 choose one, 0 opens all emoji.
    fn palette_key(
        &mut self,
        key: &ChannelKey,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = self.chats.get_mut(key) else {
            return false;
        };
        let Some(message) = view.palette else {
            return false;
        };
        if name == "escape" {
            view.palette = None;
            cx.notify();
            return true;
        }
        let Ok(n) = name.parse::<usize>() else {
            return false;
        };
        if n == 0 {
            let at = (view.walked_at.get()).map_or_else(Default::default, |row| row.center());
            view.palette = None;
            let what = crate::emoji_picker::PickFor::React(key.0.clone(), key.1, message);
            self.open_emoji_picker(what, at, window, cx);
            return true;
        }
        let quick = &self.config.buffer.quick_reactions;
        if let Some(emoji) = quick.split_whitespace().nth(n - 1).map(str::to_owned) {
            self.react(key.0.clone(), key.1, message, emoji, true, cx);
        }
        true
    }

    /// The whole message in words, for a screen reader.
    pub(super) fn message_in_words(&self, d: &message_parts::MessageDraw) -> String {
        if d.hidden {
            return format!("A message that can't be read here, {}", d.time_text);
        }
        let (s, msg) = (d.s, d.msg);
        let mut out = format!("{}, {}", s.author_name(d.space, msg), d.time_text);
        if let Some(reply) = &d.m.reply {
            out.push_str(&format!(", answering {}", reply.author));
        }
        out.push_str(": ");
        let revealed = d.view.is_some_and(|v| v.revealed.contains(&d.id));
        if s.blocked.contains(&msg.author.id) && !revealed {
            out.push_str("from someone you blocked");
            return out;
        }
        out.push_str(&view::plain_text(s, d.space, &msg.content, 4000));
        let mut more = Vec::new();
        for file in &msg.attachments {
            let described = file.sealed.as_ref().and_then(|f| f.alt.clone());
            more.push(match described {
                Some(alt) => format!("{}: {alt}", file.filename),
                None => file.filename.clone(),
            });
        }
        if msg.edited_at.is_some() {
            more.push(EDITED.to_owned());
        }
        for r in msg.reactions.iter().take(5) {
            more.push(format!("{} {}", r.count, r.emoji));
        }
        if !more.is_empty() {
            if !msg.content.is_empty() {
                out.push_str(". ");
            }
            out.push_str(&more.join(", "));
        }
        out
    }

    /// The newest message of the chat I am in, to be read out as it comes (`announcer`): not
    /// mine, and not one that was there when the chat opened.
    pub fn news_to_read(&self, window: &Window) -> Option<String> {
        if !self.config.general.read_new_messages || !window.is_a11y_active() {
            return None;
        }
        let (inst, channel) = self.active_chat()?;
        let store = self.core.store();
        let s = store.instance(&inst)?;
        let msg = s.window(channel)?.messages.last()?;
        let fresh = now_ms() - (msg.created_at() as i64) < 20_000;
        let unread = msg.lock == hermes_client_core::proto::e2ee::MessageLock::NotForThisDevice;
        if !fresh
            || unread
            || s.me_id() == Some(msg.author.id)
            || s.blocked.contains(&msg.author.id)
        {
            return None;
        }
        let space = s.space_of(channel);
        let mut text = view::plain_text(s, space, &msg.content, 1000);
        if text.is_empty() {
            text = hermes_client_core::files::summary(&msg.attachments);
        }
        Some(format!("{}: {text}", s.author_name(space, msg)))
    }
}

impl ChatView {
    fn message_ids(&self) -> Vec<Id> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                Row::Message(m) => Some(m.id),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walking_stops_at_the_oldest_and_leaves_past_the_newest() {
        let ids = [Id(1), Id(2), Id(3)];
        assert_eq!(step(&ids, None, -1), Some(Id(3)));
        assert_eq!(step(&ids, Some(Id(3)), -1), Some(Id(2)));
        assert_eq!(step(&ids, Some(Id(1)), -1), Some(Id(1)));
        assert_eq!(step(&ids, Some(Id(1)), 10), Some(Id(3)));
        assert_eq!(step(&ids, Some(Id(3)), 1), None, "back to the box");
        assert_eq!(step(&ids, Some(Id(9)), -1), Some(Id(3)), "it was deleted");
        assert_eq!(step(&[], None, -1), None);
    }
}
