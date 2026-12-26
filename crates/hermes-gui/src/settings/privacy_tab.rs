//! Privacy and safety.

use super::*;
use crate::ui::ButtonKind;

pub(crate) const DM_FROM: [(DmFrom, &str, &str); 3] = [
    (
        DmFrom::Everyone,
        "Everyone",
        "Anyone on this Hermes server.",
    ),
    (
        DmFrom::Spaces,
        "People in my servers",
        "Only people who share a server with you, and your friends.",
    ),
    (DmFrom::Nobody, "Nobody", "Only your friends."),
];

impl Shell {
    /// The account's server-side privacy and this device's keys, for the Privacy tab; empty when
    /// not signed in.
    pub(super) fn account_privacy_groups(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(inst) = self.account_instance() else {
            return Vec::new();
        };
        let privacy = {
            let store = self.core.store();
            match store.instance(&inst) {
                Some(s) if s.me.is_some() => s.privacy,
                _ => return Vec::new(),
            }
        };
        let many = self.core.instance_ids().len() > 1;
        let device = self.core.my_device_id(&inst).unwrap_or_default();
        let dm_from = privacy.dm_from;
        let privacy_rows = vec![
            setting_below(
                "Direct messages from",
                "Who can start a conversation with you.",
                crate::ui::radio_list(
                    self,
                    "dm-from",
                    DM_FROM
                        .iter()
                        .map(|(_, name, hint)| {
                            (SharedString::from(*name), Some(SharedString::from(*hint)))
                        })
                        .collect(),
                    DM_FROM.iter().position(|(v, ..)| *v == dm_from),
                    |this, n, _, cx| {
                        this.set_privacy(
                            UpdatePrivacyRequest {
                                dm_from: Some(DM_FROM[n].0),
                                ..UpdatePrivacyRequest::default()
                            },
                            cx,
                        );
                    },
                    cx,
                ),
            ),
            setting_fit(
                "Message requests",
                "Messages from anyone else wait in Requests. Off: they cannot message you.",
                {
                    let on = privacy.message_requests;
                    crate::ui::switch(
                        self,
                        "allow-requests",
                        on,
                        true,
                        move |this, _, cx| {
                            this.set_privacy(
                                UpdatePrivacyRequest {
                                    message_requests: Some(!on),
                                    ..UpdatePrivacyRequest::default()
                                },
                                cx,
                            );
                        },
                        cx,
                    )
                    .aria_label("Message requests")
                },
            ),
            setting_fit(
                "Show when I was last online",
                "On your profile, for people who share a server with you and your friends.",
                {
                    let on = privacy.show_last_online;
                    crate::ui::switch(
                        self,
                        "show-last-online",
                        on,
                        true,
                        move |this, _, cx| {
                            this.set_privacy(
                                UpdatePrivacyRequest {
                                    show_last_online: Some(!on),
                                    ..UpdatePrivacyRequest::default()
                                },
                                cx,
                            );
                        },
                        cx,
                    )
                    .aria_label("Show when I was last online")
                },
            ),
        ];
        let title = if many {
            format!("Who can reach you as {}", self.core.account_label(&inst))
        } else {
            "Who can reach you".to_owned()
        };
        let mut key_rows = vec![setting_fit(
            "This device",
            &format!(
                "{} · only your and their devices can read DMs, files and calls.",
                device.chars().take(16).collect::<String>()
            ),
            crate::ui::button(
                self,
                "device-id-copy",
                self.copy_label("device-id-copy", "Copy ID"),
                ButtonKind::Secondary,
                !device.is_empty(),
                move |this, _, cx| {
                    this.copy_from("device-id-copy", device.clone(), "Device ID", cx);
                },
                cx,
            ),
        )];
        if self.core.can_recover_keys(&inst) {
            key_rows.extend(self.recovery_rows(&inst, cx));
        }
        vec![
            group(&title, privacy_rows),
            group("End-to-end encryption", key_rows),
        ]
    }

    /// Whether my password opens my messages (docs/e2ee.md, "Easy sign-in").
    fn easy_sign_in_row(&self, inst: &InstanceId, cx: &mut Context<Self>) -> AnyElement {
        let status = self.core.key_status(inst);
        let (hint, label) = if status.needs_password {
            (
                "Paused: your password was reset. Enter it once to turn this back on.",
                "Enter password…",
            )
        } else if status.easy && !status.here {
            (
                "On for your account. Enter your password to read your older messages here too.",
                "Enter password…",
            )
        } else if status.easy {
            (
                "On: name and password are enough to read your messages on a new device. Your \
                 server keeps your keys sealed and can't open them.",
                "Turn off",
            )
        } else {
            (
                "Off: a new device needs another of your devices, or your recovery key, to read \
                 older messages.",
                "Turn on",
            )
        };
        let on = status.easy && status.here && !status.needs_password;
        let inst = inst.clone();
        let button =
            crate::ui::Button::new("easy-sign-in", label).on_click(move |this, window, cx| {
                if on {
                    this.open_form_easy_sign_in_off(inst.clone(), window, cx);
                } else {
                    this.open_form_easy_sign_in(inst.clone(), window, cx);
                }
            });
        let button = if on { button } else { button.primary() };
        setting_fit(
            "Easy sign-in",
            hint,
            button.render(self, cx).into_any_element(),
        )
    }

    /// The recovery key, and bringing keys to this device (docs/e2ee.md, "Keeping your keys").
    fn recovery_rows(&self, inst: &InstanceId, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let on = self.core.recovery_key_on(inst);
        let elsewhere = !on && self.core.key_status(inst).recovery;
        let ago = |at: i64| {
            hermes_client_core::time::ago(hermes_client_core::now_ms(), at, self.utc_offset)
                .to_lowercase()
        };
        let hint = if let Some(since) = self.core.backup_failing_since(inst).filter(|_| on) {
            format!(
                "On, but the newest keys are not backed up: it has not worked since {}. Hermes \
                 keeps trying.",
                ago(since)
            )
        } else if on {
            let when = self
                .core
                .backed_up_at(inst)
                .map(|at| format!(" Last backed up {}.", ago(at)));
            format!(
                "On: your server keeps your keys, sealed so only this key opens them.{}",
                when.unwrap_or_default()
            )
        } else if elsewhere {
            "On for your account, but not on this device: enter it here, and this device reads \
             your older messages and joins the backup."
                .to_owned()
        } else {
            "Off. Keeps your older messages readable if you lose your devices and forget your \
             password."
                .to_owned()
        };
        let pair = |first: gpui_kit::Stateful<gpui_kit::Div>,
                    second: gpui_kit::Stateful<gpui_kit::Div>| {
            div()
                .flex()
                .gap(px(8.))
                .child(first)
                .child(second)
                .into_any_element()
        };
        let (a, b, c, d) = (inst.clone(), inst.clone(), inst.clone(), inst.clone());
        let recovery = if on {
            pair(
                crate::ui::Button::new("recovery-new", "New key")
                    .on_click(move |this, window, cx| {
                        this.open_recovery_setup(a.clone(), window, cx);
                    })
                    .render(self, cx),
                crate::ui::Button::new("recovery-turn-off", "Turn off")
                    .on_click(move |this, _, cx| this.open_recovery_off(b.clone(), cx))
                    .render(self, cx),
            )
        } else {
            let label = if elsewhere { "Enter it…" } else { "Set up" };
            crate::ui::Button::new("recovery-set-up", label)
                .primary()
                .on_click(move |this, window, cx| {
                    this.open_recovery_setup(a.clone(), window, cx);
                })
                .render(self, cx)
                .into_any_element()
        };
        let mut rows = Vec::new();
        if self.core.has_easy_sign_in(inst) {
            rows.push(self.easy_sign_in_row(inst, cx));
        }
        rows.extend([
            setting_fit("Recovery key", &hint, recovery),
            setting_fit(
                "Bring my keys here",
                "So older messages open on this device: from another device you are signed in \
                 on, or with your recovery key.",
                pair(
                    crate::ui::Button::new("keys-from-device", "From a device")
                        .on_click(move |this, _, cx| this.open_key_link(c.clone(), cx))
                        .render(self, cx),
                    crate::ui::Button::new("keys-from-recovery", "Recovery key")
                        .on_click(move |this, window, cx| {
                            this.open_recovery_restore(d.clone(), window, cx);
                        })
                        .render(self, cx),
                ),
            ),
        ]);
        rows
    }

    pub(super) fn tab_privacy(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut groups = self.account_privacy_groups(cx);
        let device = group(
            "What this device tells the server",
            vec![
                flag!(
                    self,
                    cx,
                    "Show others when I am typing",
                    "",
                    privacy.send_typing
                ),
                flag!(
                    self,
                    cx,
                    "Sync what I have read",
                    "Off: the server is not told, and your other devices will not know either.",
                    privacy.send_read_marks
                ),
                setting_fit(
                    "Close the microphone while muted",
                    "The system then shows it as unused. Unmuting takes a moment longer.",
                    {
                        let on = self.config.voice.close_mic_when_muted;
                        crate::ui::switch(
                            self,
                            "close-mic",
                            on,
                            true,
                            move |this, _, cx| {
                                this.change_voice(cx, |voice| voice.close_mic_when_muted = !on);
                            },
                            cx,
                        )
                        .aria_label("Close the microphone while muted")
                    },
                ),
                flag!(
                    self,
                    cx,
                    "Show this computer's name to my server",
                    "So you can tell your devices apart under Account. Takes effect when \
                        that list next loads.",
                    privacy.send_device_name
                ),
                flag!(
                    self,
                    cx,
                    "Search on this device only",
                    "Older unencrypted messages are then not found.",
                    privacy.local_search_only
                ),
                setting_below(
                    "Warn about unencrypted chats",
                    "A popup when opening a chat the server can read. The note above \
                        the message box is always there.",
                    // Long choices: one under the other, not a bar across the card.
                    {
                        let current = self.config.privacy.warn_unencrypted;
                        crate::ui::radio_list(
                            self,
                            "settings-warn-unencrypted",
                            crate::unencrypted::WARN_CHOICES
                                .iter()
                                .map(|(_, label)| (SharedString::from(*label), None))
                                .collect(),
                            crate::unencrypted::WARN_CHOICES
                                .iter()
                                .position(|(v, _)| *v == current),
                            |this, n, _, cx| {
                                this.set_warn_unencrypted(
                                    crate::unencrypted::WARN_CHOICES[n].0,
                                    cx,
                                );
                            },
                            cx,
                        )
                    },
                ),
            ],
        );
        // Before the keys: what the server is told comes with who can reach you.
        let at = groups.len().min(1);
        groups.insert(at, device);
        page_body("Privacy & safety", None, groups)
    }
}
