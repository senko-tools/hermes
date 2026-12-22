//! What end-to-end encryption shows in the window (docs/e2ee.md): the dialog with a conversation's
//! safety number, the warning about someone's new device, and the marks on messages.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Div, FontWeight, div};
use hermes_client_core::proto::e2ee::MessageLock;
use hermes_client_core::proto::id::Id;
use hermes_client_core::secure::ConversationKeys;

use crate::assets::{self, icon};
use crate::modal::{dialog, error_line, heading, paragraph};
use crate::shell::Shell;
use crate::theme::{self, px};
use hermes_client_core::InstanceId;

/// The open safety number dialog.
pub struct KeysDialog {
    inst: InstanceId,
    channel: Id,
    keys: Option<Result<ConversationKeys, String>>,
}

/// The word or two beside a message's time when its encryption is not the normal case, in muted
/// text like "edited". `None`: nothing to say (encrypted as expected, or a plain chat).
pub fn lock_label(lock: MessageLock, private: bool) -> Option<&'static str> {
    match lock {
        // Encrypted is the normal case. Unencrypted chats say so above the composer.
        MessageLock::Sealed => None,
        MessageLock::NotForThisDevice => Some("no key"),
        MessageLock::Tampered => Some("unverified"),
        // In clear where everything is encrypted, or a DM message from before encryption (or a
        // server's forgery): either way, not encrypted.
        MessageLock::Unsealed => Some("not encrypted"),
        MessageLock::Plain if private => Some("not encrypted"),
        MessageLock::Plain => None,
    }
}

/// `lock_label` drawn: caption size, the time's muted colour; "unverified" alone keeps a hint of
/// warning, since it may mean someone changed the message.
pub fn lock_mark(lock: MessageLock, private: bool) -> Option<Div> {
    let label = lock_label(lock, private)?;
    let color = if lock == MessageLock::Tampered {
        theme::mix(theme::text_tertiary(), theme::warning(), 0.5)
    } else {
        theme::text_tertiary()
    };
    Some(
        div()
            .flex_shrink_0()
            .whitespace_nowrap()
            .text_size(theme::caption_size())
            .text_color(color)
            .child(label),
    )
}

impl Shell {
    /// Opens the safety number of a conversation; asks the server for the latest keys.
    pub fn open_keys_dialog(&mut self, inst: InstanceId, channel: Id, cx: &mut Context<Self>) {
        self.cancel_closing("keys-dialog");
        self.keys_dialog = Some(KeysDialog {
            inst: inst.clone(),
            channel,
            keys: None,
        });
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                core.conversation_keys(&inst, channel)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |this, result, _, cx| {
                if let Some(open) = &mut this.keys_dialog
                    && open.channel == channel
                {
                    open.keys = Some(result);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub fn render_keys_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.keys_dialog.as_ref()?;
        let name_of = |user: Id| {
            let store = self.core.store();
            store
                .instance(&open.inst)
                .map_or_else(|| user.to_string(), |s| s.display_name(None, user))
        };
        let details: AnyElement = match &open.keys {
            None => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(paragraph("Asking for the latest keys…"))
                .child(theme::skeleton("keys", 3))
                .into_any_element(),
            Some(Err(err)) => {
                error_line(self, "encryption-error", err.clone(), cx).into_any_element()
            }
            Some(Ok(keys)) => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .p(px(12.))
                        .rounded(theme::row_radius())
                        .bg(theme::raised())
                        .font_family(theme::mono_font())
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::body_size())
                        .child(keys.safety_number.clone()),
                )
                .child({
                    let (inst, channel) = (open.inst.clone(), open.channel);
                    let verified = self.core.conversation_verified(&inst, channel);
                    crate::ui::Button::new(
                        "keys-verified",
                        if verified {
                            "Verified: forget this"
                        } else {
                            "We compared these numbers"
                        },
                    )
                    .on_click(move |this, _, cx| {
                        this.core
                            .set_conversation_verified(&inst, channel, !verified);
                        cx.notify();
                    })
                    .render(self, cx)
                })
                .children(keys.devices.iter().map(|(user, devices)| {
                    let list = devices
                        .iter()
                        .map(|d| d.chars().take(8).collect::<String>())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let devices_word = if devices.len() == 1 {
                        "device"
                    } else {
                        "devices"
                    };
                    div()
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child(format!(
                            "{}: {} {devices_word} ({list})",
                            name_of(*user),
                            devices.len()
                        ))
                }))
                .into_any_element(),
        };
        Some(dialog(
            "keys-dialog",
            480.,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(heading("End-to-end encrypted"))
                .child(paragraph(
                    "Messages, files and calls here are encrypted on your device and can only be \
                     read on the devices of the people in this conversation, not by the server.",
                ))
                .child(paragraph(
                    "To be sure nobody slipped their own keys in, compare this number with them \
                     some other way, like in person. It should be the same on all your screens.",
                ))
                .child(details)
                .child(
                    div().flex().justify_end().child(
                        crate::ui::Button::new("keys-close", "Close")
                            .on_click(|this, _, cx| {
                                this.close_later("keys-dialog", |s| s.keys_dialog = None, cx);
                                cx.notify();
                            })
                            .render(self, cx),
                    ),
                ),
        ))
    }

    /// Over the message box of a conversation in which someone has a device I do not know yet.
    pub fn render_new_devices(
        &self,
        inst: &InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let users = self.core.new_devices(inst, channel);
        if users.is_empty() {
            return None;
        }
        let text = {
            let store = self.core.store();
            let s = store.instance(inst)?;
            let me = s.me_id();
            let names = users
                .iter()
                .map(|u| {
                    if Some(*u) == me {
                        "You".to_owned()
                    } else {
                        s.display_name(None, *u)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            if users.iter().all(|u| Some(*u) == me) {
                "You signed in on a new device. It can read your messages too. If that wasn't \
                 you, sign it out in Settings, Account, and change your password."
                    .to_owned()
            } else {
                format!(
                    "New device: {names}. Messages from now on can be read there too. If that is \
                     not expected, someone may be listening in."
                )
            }
        };
        let (compare_inst, ok_inst) = (inst.clone(), inst.clone());
        Some(
            div()
                .flex()
                .flex_shrink_0()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .mx(px(16.))
                .mb(px(6.))
                .p(px(8.))
                .rounded(theme::row_radius())
                .bg(theme::raised())
                .border_1()
                .border_color(theme::warning())
                .text_size(theme::secondary_size())
                .child(icon(assets::LOCK, 16., theme::warning()))
                .child(div().flex_1().min_w(px(200.)).child(text))
                .child(
                    crate::ui::Button::new("new-device-compare", "Compare numbers")
                        .on_click(move |this, _, cx| {
                            this.open_keys_dialog(compare_inst.clone(), channel, cx);
                        })
                        .render(self, cx),
                )
                .child(
                    crate::ui::Button::new("new-device-ok", "OK")
                        .primary()
                        .on_click(move |this, _, cx| {
                            this.core.acknowledge_devices(&ok_inst, channel);
                            cx.notify();
                        })
                        .render(self, cx),
                )
                .into_any_element(),
        )
    }
}
