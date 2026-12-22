//! The line under a run of messages this device cannot read: what is happening, and what to do.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, div};
use hermes_client_core::InstanceId;
use hermes_client_core::channel_keys::{
    HISTORY_HIDDEN, TURNED_DOWN, WAITING_FOR_APPROVAL, WAITING_FOR_KEYS,
};
use hermes_client_core::proto::id::Id;
use hermes_client_core::secure::NOT_FOR_THIS_DEVICE;

use crate::assets::{self, icon};
use crate::shell::Shell;
use crate::theme::{self, px};

/// What can be done about it from here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Setup's page about my messages: password, recovery key or another device.
    Bring,
    /// Another device of mine, where the backup has been opened and did not help.
    OtherDevice,
    AskAgain,
}

/// The words for `reason` (what the core said instead of the text), and the button.
/// `backup_open`: this device has what my backup holds.
fn explain(reason: &str, count: usize, backup_open: bool) -> (String, Option<(&str, Way)>) {
    let (these, are) = if count == 1 {
        ("This message", "is")
    } else {
        ("These messages", "are")
    };
    match reason {
        NOT_FOR_THIS_DEVICE if backup_open => (
            format!(
                "{these} {are} locked for a device you used before. If you still have it, it can \
                 send its keys here."
            ),
            Some(("Get its keys", Way::OtherDevice)),
        ),
        NOT_FOR_THIS_DEVICE => (
            format!("{these} came before you signed in here. Bring your keys to read more."),
            Some(("Bring my keys", Way::Bring)),
        ),
        WAITING_FOR_KEYS => (
            format!(
                "{these} will open by themselves, once someone in this channel comes online to \
                 share its key."
            ),
            None,
        ),
        WAITING_FOR_APPROVAL => (
            format!(
                "{these} will open once someone who manages the server approves this device. They \
                 have been asked."
            ),
            None,
        ),
        TURNED_DOWN => (
            "Someone who manages the server turned this device down, so it can't read this \
             channel."
                .to_owned(),
            Some(("Ask again", Way::AskAgain)),
        ),
        HISTORY_HIDDEN => (
            format!(
                "{these} came before you could read this channel, and it doesn't share earlier \
                 messages. New ones will show."
            ),
            None,
        ),
        other => (other.to_owned(), None),
    }
}

impl Shell {
    /// Called before the store is locked for drawing: it asks for the state of my keys.
    pub(super) fn render_locked(
        &self,
        inst: &InstanceId,
        channel: Id,
        reason: &str,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = self.core.key_status(inst);
        let open = status.here || (status.backup == Some(false));
        let (text, button) = explain(reason, count, open);
        let inst = inst.clone();
        let button = button.map(|(label, way)| {
            crate::ui::Button::new(format!("locked-{channel}-{label}"), label.to_owned())
                .small()
                .on_click(move |this, window, cx| match way {
                    Way::Bring => this.open_setup_keys(inst.clone(), false, window, cx),
                    Way::OtherDevice => this.open_key_link(inst.clone(), cx),
                    Way::AskAgain => {
                        let (core, inst) = (this.core.clone(), inst.clone());
                        this.run_status(cx, async move {
                            core.ask_for_channel_keys_again(&inst, channel).await?;
                            Ok("Asked again".to_owned())
                        });
                    }
                })
                .render(self, cx)
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .mx(px(16.))
            .my(px(6.))
            .px(px(10.))
            .py(px(6.))
            .rounded(theme::row_radius())
            .bg(theme::raised())
            .text_size(theme::secondary_size())
            .text_color(theme::text_secondary())
            .child(icon(assets::LOCK, 14., theme::text_tertiary()))
            .child(div().flex_1().min_w(px(200.)).child(text))
            .children(button)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_shows_only_where_it_can_help() {
        let button = |reason, open| explain(reason, 2, open).1.map(|(_, way)| way);
        assert_eq!(button(NOT_FOR_THIS_DEVICE, false), Some(Way::Bring));
        assert_eq!(button(NOT_FOR_THIS_DEVICE, true), Some(Way::OtherDevice));
        assert_eq!(button(TURNED_DOWN, true), Some(Way::AskAgain));
        for reason in [WAITING_FOR_KEYS, WAITING_FOR_APPROVAL, HISTORY_HIDDEN, "?"] {
            assert_eq!(button(reason, false), None);
        }
        assert!(
            explain(WAITING_FOR_KEYS, 1, true)
                .0
                .starts_with("This message")
        );
    }
}
