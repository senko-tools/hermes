//! Keys that act anywhere, before any element sees them: Escape, the message box's special keys
//! and the keybinds (PLAN.md section 15.6).

use gpui_kit::{Context, Focusable as _, KeystrokeEvent, Window};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::permissions::Permissions;
use hermes_client_core::{InstanceId, view};

use crate::keybinds::KeyAction;
use crate::menu_entries::{Action as MenuAction, Target};
use crate::results::Key;
use crate::shell::{Page, Selected, Shell};
use crate::tree::Row;

impl Shell {
    pub fn on_key(&mut self, event: &KeystrokeEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A key in a window makes it the one menus and keys act in (`shell::surface`).
        self.enter_surface(window, cx);
        let keystroke = &event.keystroke;
        if self.capture_key(keystroke, cx) {
            cx.stop_propagation();
            return;
        }
        let key = keystroke.key.as_str();
        let plain = !keystroke.modifiers.modified();
        if self.command_bar_key(key, plain) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let m = keystroke.modifiers;
        if key == "c" && m.control && !m.alt && !m.shift && self.copy_selection(cx) {
            cx.stop_propagation();
            return;
        }
        // A video that was clicked takes Space (it would type into the message box).
        if key == "space" && plain && self.space_on_media(cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key == "tab"
            && m.shift
            && !(m.control || m.alt || m.platform)
            && self.in_composer(window, cx)
        {
            self.enter_messages(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.composer_key(key, plain, window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key == "escape" && plain && self.close_top(cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.menu.is_none() && !self.dialog_open() && self.walk_key(keystroke, window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // In a menu Tab goes to the next entry, like the arrow, and not behind it.
        if key == "tab" && !(m.control || m.alt || m.platform) && self.menu.is_some() {
            let arrow = if m.shift { "up" } else { "down" };
            window.defer(cx, move |window, cx| {
                if let Ok(arrow) = gpui_kit::Keystroke::parse(arrow) {
                    window.dispatch_keystroke(arrow, cx);
                }
            });
            cx.stop_propagation();
            return;
        }
        // In a dialog Tab stays among its controls.
        if key == "tab"
            && !(m.control || m.alt || m.platform)
            && self.menu.is_none()
            && crate::modal::tab_inside(m.shift, window, cx)
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // Shift+F10 or the Menu key: the menu of the open channel, as a right-click would.
        let menu_key = key == "menu" || (key == "f10" && keystroke.modifiers.shift);
        if menu_key && self.menu.is_none() {
            if let Some((inst, channel)) = self.active_chat() {
                let bounds = window.viewport_size();
                let at = gpui_kit::point(bounds.width / 3., bounds.height / 4.);
                self.open_menu(Target::Channel(inst, channel), at, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.dialog_open() || self.menu.is_some() {
            return;
        }
        // Typing goes to a focused text field; only combos with Ctrl, Alt or Super count there.
        // The root's own focus (Linux, `Shell::root_focus`) is not a text field.
        let typing = window
            .focused(cx)
            .is_some_and(|focus| focus != self.root_focus);
        // Tab and Shift+Tab walk the controls that are tab stops (#31), from the page or from
        // one of them; a text field keeps Tab.
        if key == "tab" && !(m.control || m.alt || m.platform) {
            let on_control = self
                .control_focus
                .borrow()
                .values()
                .any(|focus| focus.is_focused(window));
            let walking = self.chats.values().any(|v| v.walk.is_focused(window));
            // What had the keyboard may be gone (a closed command bar): not a text field either.
            let gone = window.context_stack().is_empty();
            if !typing || on_control || walking || gone {
                if m.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if typing && !(m.control || m.alt || m.platform) {
            return;
        }
        if let Some(action) = self.keybinds.action(keystroke) {
            self.key_action(action, window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.plugin_key(keystroke, cx) {
            cx.stop_propagation();
            return;
        }
        // Typing while nothing has the keyboard goes into the open channel's message box, as in
        // other chat apps.
        if !typing && !(m.control || m.alt || m.platform) {
            self.type_into_composer(event, window, cx);
        }
    }

    fn type_into_composer(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.is_some() || self.open_space_page.is_some() {
            return;
        }
        let Some(text) = event.keystroke.key_char.clone() else {
            return;
        };
        let Some(key) = self.active_chat() else {
            return;
        };
        let can_send = self
            .core
            .store()
            .instance(&key.0)
            .is_some_and(|s| view::can(s, key.1, Permissions::SEND_MESSAGES));
        if can_send {
            self.insert_text(&key, &text, window, cx);
            cx.stop_propagation();
        }
    }

    /// Closes the top dialog, menu or page. `false` if none is open.
    fn close_top(&mut self, cx: &mut Context<Self>) -> bool {
        // What is open over the window first, in its order (`overlay.rs`).
        if let Some(top) = self.top_overlay() {
            self.close_overlay(top, cx);
            return true;
        }
        if self.open_space_page.take().is_some() {
            return true;
        }
        if let Some(page) = self.settings.take() {
            self.settings_tab = page.tab;
            if page.mic_test {
                self.core.set_mic_test(false);
            }
            self.core.set_level_meter(false);
            return true;
        }
        if matches!(self.page, Page::Voice(..)) && self.enlarged_share.take().is_some() {
            return true;
        }
        if let Some(key) = self.active_chat()
            && let Some(view) = self.chats.get_mut(&key)
            && !view.selected.is_empty()
        {
            view.clear_selection();
            return true;
        }
        false
    }

    fn command_bar_key(&mut self, key: &str, plain: bool) -> bool {
        let Some(bar) = &mut self.command_bar else {
            return false;
        };
        if !plain {
            return false;
        }
        match key {
            "up" => bar.move_selection(-1),
            "down" => bar.move_selection(1),
            _ => return false,
        }
        true
    }

    /// Whether the open chat's message box has the keyboard, with nothing over it.
    fn in_composer(&self, window: &Window, cx: &Context<Self>) -> bool {
        !self.dialog_open()
            && self.menu.is_none()
            && self
                .active_chat()
                .and_then(|key| self.chats.get(&key))
                .is_some_and(|v| v.input.read(cx).focus_handle(cx).is_focused(window))
    }

    /// The keys the open chat's message box treats specially while it has the keyboard.
    fn composer_key(
        &mut self,
        key: &str,
        plain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !plain
            || self.dialog_open()
            || self.menu.is_some()
            || self.settings.is_some()
            || self.open_space_page.is_some()
        {
            return false;
        }
        let Some(channel) = self.active_chat() else {
            return false;
        };
        let Some(view) = self.chats.get_mut(&channel) else {
            return false;
        };
        if !view.input.read(cx).focus_handle(cx).is_focused(window) {
            return false;
        }
        if self
            .voice_message
            .as_ref()
            .is_some_and(|v| v.key == channel)
        {
            match key {
                "enter" => self.send_voice_message(cx),
                "escape" => self.cancel_voice_message(cx),
                _ => return false,
            }
            return true;
        }
        let count = view.suggestions.len();
        if count > 0 {
            match key {
                "up" => view.suggestion = (view.suggestion + count - 1) % count,
                "down" => view.suggestion = (view.suggestion + 1) % count,
                "enter" | "tab" => {
                    let chosen = view.suggestion;
                    self.accept_suggestion(&channel, chosen, window, cx);
                }
                "escape" => view.suggestions.clear(),
                _ => return false,
            }
            return true;
        }
        match key {
            "up" if view.input.read(cx).value().trim().is_empty() => {
                self.edit_last(&channel, window, cx);
                true
            }
            "escape" => {
                self.composer_cancel(&channel, window, cx);
                true
            }
            _ => false,
        }
    }

    pub fn key_action(&mut self, action: KeyAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            KeyAction::CommandBar => self.open_command_bar(window, cx),
            KeyAction::NextChannel => self.step_channel(1, false, window, cx),
            KeyAction::PrevChannel => self.step_channel(-1, false, window, cx),
            KeyAction::NextUnread => self.step_channel(1, true, window, cx),
            KeyAction::PrevUnread => self.step_channel(-1, true, window, cx),
            KeyAction::Messages => self.enter_messages(window, cx),
            KeyAction::ToggleMemberList => self.toggle_members(cx),
            KeyAction::ToggleSidebar => self.toggle_sidebar(cx),
            KeyAction::Settings => self.open_settings(window, cx),
            KeyAction::ZoomIn => self.set_ui_scale(self.config.font.ui_scale + 0.1, window, cx),
            KeyAction::ZoomOut => self.set_ui_scale(self.config.font.ui_scale - 0.1, window, cx),
            KeyAction::ZoomReset => self.set_ui_scale(1.0, window, cx),
            KeyAction::MarkRead => {
                if let Some((inst, channel)) = self.active_chat() {
                    self.run_action(
                        Target::Channel(inst, channel),
                        MenuAction::MarkRead,
                        window,
                        cx,
                    );
                }
            }
            KeyAction::Search => match self.active_chat() {
                Some((inst, channel)) => self.search_from(inst, channel, window, cx),
                // From Home: every account when there are several (#100).
                None if self.several_accounts() => self.open_results(Key::SearchAll, window, cx),
                None => {
                    if let Some(inst) = self.core.instance_ids().first().cloned() {
                        self.open_results(Key::Search(inst, None), window, cx);
                    }
                }
            },
            KeyAction::ToggleMute => self.toggle_mute(cx),
            KeyAction::ToggleDeafen => self.toggle_deafen(cx),
        }
        cx.notify();
    }

    /// Opens the next or previous channel of the sidebar (only unread ones if `unread`), wrapping
    /// around.
    fn step_channel(
        &mut self,
        delta: i32,
        unread: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let channels: Vec<(InstanceId, Id, bool)> = self
            .current_tree_rows()
            .into_iter()
            .filter_map(|row| match row {
                Row::Channel {
                    inst, id, badge, ..
                }
                | Row::Dm {
                    inst, id, badge, ..
                } => Some((inst, id, badge.unread || badge.mentions > 0)),
                _ => None,
            })
            .collect();
        if channels.is_empty() {
            return;
        }
        let current = self.active_chat();
        let start =
            current.and_then(|(i, c)| channels.iter().position(|(ci, cc, _)| *ci == i && *cc == c));
        let unread_flags: Vec<bool> = channels.iter().map(|(_, _, u)| *u).collect();
        if let Some(index) = step_index(&unread_flags, start, delta, unread) {
            let (inst, id, _) = &channels[index];
            self.select(inst.clone(), *id, window, cx);
        }
    }

    /// The rows of what the sidebar lists now.
    fn current_tree_rows(&self) -> Vec<Row> {
        let store = self.core.store();
        let core = &self.core;
        let mut out = Vec::new();
        match &self.selected {
            Selected::Home => {
                for inst in core.instance_ids() {
                    if let Some(s) = store.instance(&inst) {
                        crate::tree::dm_rows(
                            s,
                            &inst,
                            None,
                            &|i, u| core.is_speaking(i, u),
                            &mut out,
                        );
                    }
                }
            }
            Selected::Space(inst, space) => {
                if let Some(s) = store.instance(inst) {
                    crate::tree::space_rows(
                        s,
                        inst,
                        *space,
                        &self.collapsed,
                        None,
                        &|i, u| core.is_speaking(i, u),
                        &mut out,
                    );
                }
            }
        }
        out
    }
}

/// Which of the sidebar's channels (`unread` flags in order) to open, `delta` steps from
/// `start`, wrapping around; with `only_unread`, the nearest unread one that way. From no
/// channel, forward starts at the first and backward at the last.
fn step_index(
    unread: &[bool],
    start: Option<usize>,
    delta: i32,
    only_unread: bool,
) -> Option<usize> {
    let len = i32::try_from(unread.len()).ok()?;
    (1..=len)
        .map(|step| match start {
            Some(s) => (s as i32 + delta * step).rem_euclid(len) as usize,
            None if delta > 0 => (step - 1) as usize,
            None => (len - step) as usize,
        })
        .find(|&index| !only_unread || unread[index])
}

#[cfg(test)]
mod step_tests {
    use super::step_index;

    #[test]
    fn steps_wrap_around_and_can_skip_to_unread_ones() {
        let flags = [false, true, false, false];
        assert_eq!(step_index(&flags, Some(0), 1, false), Some(1));
        assert_eq!(
            step_index(&flags, Some(0), -1, false),
            Some(3),
            "wraps backwards"
        );
        assert_eq!(
            step_index(&flags, Some(3), 1, false),
            Some(0),
            "wraps forwards"
        );
        assert_eq!(
            step_index(&flags, Some(2), 1, true),
            Some(1),
            "the next unread, around"
        );
        assert_eq!(step_index(&flags, None, 1, false), Some(0));
        assert_eq!(step_index(&flags, None, -1, false), Some(3));
        assert_eq!(
            step_index(&[false; 3], Some(0), 1, true),
            None,
            "nothing unread"
        );
        assert_eq!(step_index(&[], None, 1, false), None);
    }
}
