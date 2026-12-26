//! Setup's pages.

use gpui_kit::prelude::*;
use gpui_kit::{AnimationExt as _, AnyElement, Context, Div, SharedString, div};
use hermes_client_core::password::{self, Strength};
use hermes_client_core::proto::api::{EmailMode, RegistrationMode, UpdatePrivacyRequest};
use hermes_client_core::{CertStatus, InstanceId, Probe};

use super::{Account, AddInstance, DIALOG, Step, Tab};
use crate::assets::{self, icon};
use crate::modal::{dialog, error_line, heading, paragraph};
use crate::settings::{DM_FROM, setting_below, setting_fit};
use crate::shell::Shell;
use crate::theme::{self, px};
use crate::ui::Button;

impl Shell {
    pub fn render_add_instance(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.add_instance.as_ref()?;
        // Each page, and each tab of the account page, fades in where the last one was.
        let (page, body) = match &state.step {
            Step::Address => ("address", self.setup_server(state, cx)),
            Step::Fingerprint { probe, .. } => {
                ("fingerprint", self.setup_certificate(state, probe, cx))
            }
            Step::Account(account) => (
                match account.tab {
                    Tab::SignIn => "sign-in",
                    Tab::Register => "register",
                },
                self.setup_account(state, account, cx),
            ),
            Step::Messages(account) => ("messages", self.setup_messages(state, account, cx)),
            Step::Email { account, sent } => (
                "email",
                self.setup_email(state, account, sent.as_deref(), cx),
            ),
            Step::Reset {
                sent, needs_totp, ..
            } => ("reset", self.setup_reset(state, *sent, *needs_totp, cx)),
            Step::Keys(inst) => ("keys", self.setup_keys(state, inst, cx)),
            Step::Extras(inst) => ("extras", self.setup_extras(state, inst, cx)),
        };
        Some(dialog(
            DIALOG,
            480.,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .children(body)
                .with_animation(
                    SharedString::from(format!("{DIALOG}-{page}")),
                    gpui_kit::Animation::new(theme::fade()).with_easing(gpui_kit::ease_out_quint()),
                    |d, t| d.opacity(t),
                ),
        ))
    }

    pub(super) fn setup_cancel(&self, label: &'static str, cx: &Context<Self>) -> AnyElement {
        Button::new("add-cancel", label)
            .on_click(|this, _, cx| this.close_setup(cx))
            .render(self, cx)
            .into_any_element()
    }

    pub(super) fn setup_back(&self, cx: &Context<Self>) -> AnyElement {
        Button::new("add-back", "Back")
            .on_click(|this, window, cx| this.add_instance_back(window, cx))
            .render(self, cx)
            .into_any_element()
    }

    pub(super) fn setup_error(
        &self,
        state: &AddInstance,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let error = state.error.clone()?;
        Some(error_line(self, "add-instance-error", error, cx).into_any_element())
    }

    /// Which server: the ones known by name, or an address or invite link of another.
    fn setup_server(&self, state: &AddInstance, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut body = Vec::new();
        body.push(
            heading(if state.first {
                "Welcome to Hermes"
            } else {
                "Add an account"
            })
            .into_any_element(),
        );
        body.push(
            paragraph("Your account lives on a server, run by someone you trust or by yourself.")
                .into_any_element(),
        );
        if state.known.is_empty() {
            body.pop();
            body.push(paragraph("Paste an invite link or an address.").into_any_element());
        } else {
            let mut options: Vec<(SharedString, Option<SharedString>)> = vec![(
                "I have an invite link or an address".into(),
                Some("Paste what someone sent you".into()),
            )];
            options.extend(state.known.iter().map(|s| {
                (
                    SharedString::from(s.name.clone()),
                    Some(SharedString::from(s.host.display())),
                )
            }));
            body.push(
                crate::ui::radio_list(
                    self,
                    "setup-server",
                    options,
                    Some(state.chosen.map_or(0, |n| n + 1)),
                    move |this, n, window, cx| {
                        if let Some(dialog) = &mut this.add_instance
                            && !dialog.busy
                        {
                            dialog.chosen = n.checked_sub(1);
                            dialog.error = None;
                            if n == 0 {
                                dialog
                                    .address
                                    .clone()
                                    .update(cx, |input, cx| input.focus(window, cx));
                            }
                        }
                        cx.notify();
                    },
                    cx,
                )
                .into_any_element(),
            );
        }
        if state.chosen.is_none() {
            body.push(
                crate::ui::TextField::new(&state.address)
                    .large()
                    .render(self, cx)
                    .into_any_element(),
            );
        }
        body.extend(self.setup_error(state, cx));
        let go = Button::new(
            "add-go",
            if state.busy {
                "Connecting…"
            } else {
                "Continue"
            },
        )
        .primary()
        .disabled(state.busy)
        .on_click(|this, _, cx| this.submit_address(cx))
        .render(self, cx);
        let host_your_own = crate::ui::text_link(self, "setup-host", "Host your own", cx)
            .text_size(theme::secondary_size())
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_guide("self-hosting.md", cx);
            }));
        body.push(buttons(vec![
            host_your_own.into_any_element(),
            spacer(),
            self.setup_cancel(if state.first { "Not now" } else { "Cancel" }, cx),
            go.into_any_element(),
        ]));
        body
    }

    fn setup_certificate(
        &self,
        state: &AddInstance,
        probe: &Probe,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut body: Vec<AnyElement> = Vec::new();
        let changed = match probe.cert {
            CertStatus::Changed { pinned } => Some(pinned),
            _ => None,
        };
        body.push(
            heading(if changed.is_some() {
                "The certificate changed"
            } else {
                "Check this certificate"
            })
            .into_any_element(),
        );
        body.push(
            paragraph(match changed {
                Some(_) => format!(
                    "{} shows a different certificate than last time. If its owner \
                     re-generated it, trust the new one. Otherwise someone may be \
                     intercepting the connection.",
                    probe.host.display()
                ),
                None => format!(
                    "{} uses a self-signed certificate. Compare this fingerprint with \
                     what the server's owner gave you.",
                    probe.host.display()
                ),
            })
            .into_any_element(),
        );
        if let Some(pinned) = changed {
            body.push(fingerprint_line("Was", pinned.colon_hex()));
            body.push(fingerprint_line("Now", probe.fingerprint.colon_hex()));
        } else {
            body.push(fingerprint_line("SHA-256", probe.fingerprint.colon_hex()));
        }
        body.extend(self.setup_error(state, cx));
        let trust = crate::ui::Button::new(
            "add-trust",
            if changed.is_some() {
                "Trust the new one"
            } else {
                "Trust it"
            },
        )
        .kind(if changed.is_some() {
            crate::ui::ButtonKind::Danger
        } else {
            crate::ui::ButtonKind::Primary
        })
        .on_click(|this, window, cx| this.trust_certificate(window, cx))
        .render(self, cx);
        body.push(buttons(vec![
            self.setup_back(cx),
            spacer(),
            self.setup_cancel("Cancel", cx),
            trust.into_any_element(),
        ]));
        body
    }

    fn setup_account(
        &self,
        state: &AddInstance,
        account: &Account,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut body: Vec<AnyElement> = Vec::new();
        let (busy, tab) = (state.busy, account.tab);
        body.push(heading(account.name.clone()).into_any_element());
        if !account.description.is_empty() {
            body.push(paragraph(account.description.clone()).into_any_element());
        }
        body.push(caption(account.host.display()));
        if let Some(space) = account.preview.as_ref().and_then(|p| p.space.as_ref()) {
            let members = if space.member_count == 1 {
                "1 member".to_owned()
            } else {
                format!("{} members", space.member_count)
            };
            body.push(
                paragraph(format!("You're invited to {} ({members})", space.name))
                    .into_any_element(),
            );
        }
        body.push(
            div()
                .flex()
                .gap(px(6.))
                .child(tab_button(self, "Sign in", Tab::SignIn, tab, cx))
                .child(tab_button(self, "Create account", Tab::Register, tab, cx))
                .into_any_element(),
        );
        // Said before anything is filled in: without an invite there is nothing to fill in.
        if tab == Tab::Register && !account.can_register() {
            body.push(
                paragraph(match account.registration {
                    RegistrationMode::Closed => {
                        "This server takes new people only when its owner invites them. Paste \
                         your invite here."
                    }
                    _ => {
                        "This server takes new people with an invite. Ask someone who is on it \
                         for a link, and paste it here."
                    }
                })
                .into_any_element(),
            );
            body.push(
                crate::ui::TextField::new(&state.invite)
                    .large()
                    .render(self, cx)
                    .into_any_element(),
            );
            body.extend(self.setup_error(state, cx));
            let go = Button::new(
                "add-invite",
                if busy { "Please wait…" } else { "Use invite" },
            )
            .primary()
            .disabled(busy)
            .on_click(|this, window, cx| this.submit_invite(window, cx))
            .render(self, cx);
            body.push(buttons(vec![
                self.setup_back(cx),
                spacer(),
                self.setup_cancel("Cancel", cx),
                go.into_any_element(),
            ]));
            return body;
        }
        for input in [&state.username, &state.password] {
            body.push(
                crate::ui::TextField::new(input)
                    .large()
                    .render(self, cx)
                    .into_any_element(),
            );
        }
        if tab == Tab::Register {
            let name = state.username.read(cx).value().to_string();
            body.push(strength_line(&state.password.read(cx).value(), &name));
        } else if account.email_mode != EmailMode::Off {
            body.push(
                div()
                    .flex()
                    .child(
                        Button::new("add-forgot", "Forgot your password?")
                            .disabled(busy)
                            .on_click(|this, window, cx| this.open_reset(window, cx))
                            .render(self, cx),
                    )
                    .into_any_element(),
            );
        }
        // Several accounts on one address are fine (#100): say what signing in does.
        let typed = state.username.read(cx).value().trim().to_owned();
        let here: Vec<&hermes_client_core::config::InstanceEntry> = self
            .config
            .instances
            .iter()
            .filter(|e| e.url == account.host)
            .collect();
        let note = if here.iter().any(|e| e.username.eq_ignore_ascii_case(&typed)) {
            Some(format!(
                "@{typed} is already on this computer: this signs it in again."
            ))
        } else {
            match here.as_slice() {
                [] => None,
                [one] => Some(format!(
                    "You also have @{} here. This adds a second account beside it.",
                    one.username
                )),
                _ => Some(format!(
                    "You have {} accounts here already. This adds another beside them.",
                    here.len()
                )),
            }
        };
        if let Some(note) = note {
            body.push(caption(note));
        }
        body.extend(self.setup_error(state, cx));
        let go = Button::new(
            "add-submit",
            match (busy, tab) {
                (true, _) => "Please wait…",
                (false, Tab::SignIn) => "Sign in",
                (false, Tab::Register)
                    if account.easy_offered || account.email_mode != EmailMode::Off =>
                {
                    "Continue"
                }
                (false, Tab::Register) => "Create account",
            },
        )
        .primary()
        .disabled(busy)
        .on_click(|this, _, cx| this.submit_account(cx))
        .render(self, cx);
        body.push(buttons(vec![
            self.setup_back(cx),
            spacer(),
            self.setup_cancel("Cancel", cx),
            go.into_any_element(),
        ]));
        body
    }

    /// Before a new account is made: whether its password also opens its messages.
    fn setup_messages(
        &self,
        state: &AddInstance,
        account: &Account,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let options = [
            (
                "Easy sign-in (recommended)",
                "Your name and password are enough to read your messages on a new device. The \
                 server never gets the password. Choose a strong one: whoever steals the \
                 server's data can try to guess it.",
            ),
            (
                "Recovery key only",
                "Your password only signs you in. On a new device you also need another device of \
                 yours, or a key that you write down. Nobody can guess that key.",
            ),
        ];
        let go = Button::new(
            "add-create",
            match state.busy {
                true => "Please wait…",
                false if account.email_mode != EmailMode::Off => "Continue",
                false => "Create account",
            },
        )
        .primary()
        .disabled(state.busy)
        .on_click(|this, window, cx| {
            this.after_messages(cx);
            this.focus_setup_email(window, cx);
        })
        .render(self, cx);
        let mut body = vec![
            heading("Your messages").into_any_element(),
            paragraph(
                "Messages are encrypted: the server can't read them, and can't open them for you \
                 either. How do you want to open them on a new device?",
            )
            .into_any_element(),
            crate::ui::radio_list(
                self,
                "setup-messages",
                options
                    .iter()
                    .map(|(name, hint)| ((*name).into(), Some((*hint).into())))
                    .collect(),
                Some(usize::from(!account.easy)),
                |this, n, _, cx| {
                    if let Some(AddInstance {
                        step: Step::Messages(account),
                        busy: false,
                        ..
                    }) = &mut this.add_instance
                    {
                        account.easy = n == 0;
                    }
                    cx.notify();
                },
                cx,
            )
            .into_any_element(),
            caption("You can change this later in Settings, Privacy.".to_owned()),
        ];
        body.extend(self.setup_error(state, cx));
        body.push(buttons(vec![
            self.setup_back(cx),
            spacer(),
            self.setup_cancel("Cancel", cx),
            go.into_any_element(),
        ]));
        body
    }

    /// Signed in: whether this device has the account's messages, and what else opens them.
    fn setup_keys(
        &self,
        state: &AddInstance,
        inst: &InstanceId,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let status = self.core.key_status(inst);
        let page = keys_page(
            &status,
            state.made,
            self.core.can_recover_keys(inst),
            self.core.has_easy_sign_in(inst),
        );
        let next = |label: &'static str| {
            Button::new("setup-next", label)
                .on_click(|this, _, cx| this.setup_after_keys(cx))
                .render(self, cx)
                .into_any_element()
        };
        let done = Button::new("setup-done", if state.first { "Next" } else { "Done" })
            .primary()
            .on_click(|this, _, cx| this.setup_after_keys(cx))
            .render(self, cx)
            .into_any_element();
        let skip = || {
            Button::new(
                "setup-skip",
                if state.skip_warned {
                    "Skip anyway"
                } else {
                    "Skip"
                },
            )
            .on_click(|this, _, cx| this.setup_skip(cx))
            .render(self, cx)
            .into_any_element()
        };
        let recovery = |label: &'static str, primary: bool| {
            let inst = inst.clone();
            let button = Button::new("setup-recovery", label);
            if primary { button.primary() } else { button }
                .on_click(move |this, window, cx| {
                    this.open_recovery_setup(inst.clone(), window, cx);
                })
                .render(self, cx)
                .into_any_element()
        };
        let password = |label: &'static str| {
            let inst = inst.clone();
            Button::new("setup-password", label)
                .primary()
                .on_click(move |this, window, cx| {
                    this.open_form_easy_sign_in(inst.clone(), window, cx);
                })
                .render(self, cx)
                .into_any_element()
        };
        let mut body = Vec::new();
        let mut say = |title: &'static str, text: &'static str| {
            body.push(heading(title).into_any_element());
            body.push(paragraph(text).into_any_element());
        };
        let actions = match page {
            KeysPage::Looking => {
                say(
                    "Your messages",
                    if state.made.is_some() {
                        "Locking your messages with your password…"
                    } else {
                        "Looking for the keys to your messages…"
                    },
                );
                vec![spacer(), next("Skip")]
            }
            KeysPage::Nothing => {
                say(
                    "You're signed in",
                    "Your messages are encrypted with a key on this device.",
                );
                vec![spacer(), done]
            }
            KeysPage::Safe => {
                say(
                    "Your messages are here",
                    "You have more than one way to open them on a new device.",
                );
                vec![spacer(), done]
            }
            KeysPage::SuggestRecovery { password: true } => {
                say(
                    "If you forget your password",
                    "Your password opens your messages on any device. If you forget it, nobody \
                     can open them for you, not even the server's owner. A recovery key can: you \
                     write it down once and keep it somewhere safe.",
                );
                vec![spacer(), skip(), recovery("Make a recovery key", true)]
            }
            KeysPage::SuggestRecovery { password: false } => {
                say(
                    "Make your recovery key",
                    "Only this device can read your messages. If it is lost or wiped, they are \
                     gone for good, unless you have a recovery key. You write it down once and \
                     keep it somewhere safe.",
                );
                vec![spacer(), skip(), recovery("Make a recovery key", true)]
            }
            KeysPage::TurnOn => {
                say(
                    "Open your messages anywhere",
                    "Only this device can read your messages. With easy sign-in, your name and \
                     password are enough on a new device too, and the server still can't read \
                     anything.",
                );
                vec![
                    spacer(),
                    skip(),
                    recovery("Recovery key only", false),
                    password("Turn on easy sign-in"),
                ]
            }
            KeysPage::Bring {
                password: with_password,
                recovery: with_key,
            } => {
                say(
                    "Bring your messages here",
                    "You're signed in, but this device can't read your older messages yet. \
                     Choose what to open them with. You can also do this later in Settings, \
                     Privacy.",
                );
                let link = inst.clone();
                let restore = inst.clone();
                let mut row = vec![spacer(), next("Later")];
                row.push(
                    Button::new("setup-link", "Another device")
                        .on_click(move |this, _, cx| this.open_key_link(link.clone(), cx))
                        .render(self, cx)
                        .into_any_element(),
                );
                if with_key {
                    row.push(
                        Button::new("setup-restore", "Recovery key")
                            .on_click(move |this, window, cx| {
                                this.open_recovery_restore(restore.clone(), window, cx);
                            })
                            .render(self, cx)
                            .into_any_element(),
                    );
                }
                if with_password {
                    row.push(password("Password"));
                }
                row
            }
        };
        let risky = matches!(page, KeysPage::SuggestRecovery { .. } | KeysPage::TurnOn);
        if state.skip_warned && risky {
            body.push(
                // Not an error, so nothing to copy.
                div()
                    .text_color(theme::danger())
                    .child(match page {
                        KeysPage::SuggestRecovery { password: true } => {
                            "Without it, a forgotten password means losing your older messages \
                             if no device of yours is still signed in."
                        }
                        KeysPage::SuggestRecovery { password: false } => {
                            "Without it, losing this device means losing all your messages."
                        }
                        _ => "Without either, losing this device means losing all your messages.",
                    })
                    .into_any_element(),
            );
        }
        body.push(buttons(actions));
        body
    }

    /// The first choices. Each one counts at once, so leaving here keeps the rest as it is.
    fn setup_extras(
        &self,
        state: &AddInstance,
        inst: &InstanceId,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let current = self.shown_theme();
        let themes =
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .children(self.themes.iter().enumerate().map(|(n, name)| {
                    let value = name.clone();
                    crate::ui::chip(
                        self,
                        ("setup-theme", n),
                        name.clone(),
                        name.as_str() == current,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.set_theme(value.clone(), cx)))
                }));
        let notify = self.config.notifications.enabled;
        let mic = state.mic_test;
        let mut rows = vec![
            setting_below("Theme", "", themes),
            setting_fit(
                "Notifications",
                "For direct messages and mentions.",
                crate::ui::switch(
                    self,
                    "setup-notifications",
                    notify,
                    true,
                    move |this, _, cx| {
                        this.set_config(|c| c.notifications.enabled = !notify, cx);
                    },
                    cx,
                )
                .aria_label("Notifications"),
            ),
        ];
        let dm_from = self
            .core
            .store()
            .instance(inst)
            .filter(|s| s.me.is_some())
            .map(|s| s.privacy.dm_from);
        if let Some(dm_from) = dm_from {
            let inst = inst.clone();
            rows.push(setting_below(
                "Who can message you",
                "",
                crate::ui::radio_list(
                    self,
                    "setup-dm-from",
                    DM_FROM
                        .iter()
                        .map(|(_, name, hint)| ((*name).into(), Some((*hint).into())))
                        .collect(),
                    DM_FROM.iter().position(|(v, ..)| *v == dm_from),
                    move |this, n, _, cx| {
                        let req = UpdatePrivacyRequest {
                            dm_from: Some(DM_FROM[n].0),
                            ..UpdatePrivacyRequest::default()
                        };
                        this.set_privacy_of(&inst, req, cx);
                    },
                    cx,
                ),
            ));
        }
        rows.push(setting_below(
            "Microphone and speakers",
            "You hear yourself: headphones avoid an echo.",
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    Button::new("setup-mic", if mic { "Stop" } else { "Try it" })
                        .on_click(move |this, _, cx| {
                            this.set_setup_mic(!mic);
                            cx.notify();
                        })
                        .render(self, cx),
                )
                .child(div().flex_1().min_w_0().child(self.level_meter(if mic {
                    self.meter_shown
                } else {
                    -60.
                }))),
        ));
        vec![
            heading("A few first choices").into_any_element(),
            paragraph("All of them are in the settings too, so you can skip this.")
                .into_any_element(),
            div().flex().flex_col().children(rows).into_any_element(),
            buttons(vec![
                spacer(),
                Button::new("setup-finish", "Start using Hermes")
                    .primary()
                    .on_click(|this, _, cx| this.close_setup(cx))
                    .render(self, cx)
                    .into_any_element(),
            ]),
        ]
    }
}

/// What the page about my messages has to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeysPage {
    /// The server has not said yet, or a new account's copy is on its way there.
    Looking,
    /// The server is too old for any of this.
    Nothing,
    /// This device has them, and a recovery key opens them too.
    Safe,
    /// This device has them; `password`: so does whoever knows the password.
    SuggestRecovery { password: bool },
    /// Nothing but this device opens them.
    TurnOn,
    /// They are locked for this device.
    Bring { password: bool, recovery: bool },
}

/// `made`: the account was created just now, with its password opening its messages or not.
fn keys_page(
    status: &hermes_client_core::key_backup::KeyStatus,
    made: Option<bool>,
    can_recover: bool,
    easy_offered: bool,
) -> KeysPage {
    match status.backup {
        None => KeysPage::Looking,
        Some(_) if !can_recover => KeysPage::Nothing,
        Some(false) => match made {
            Some(true) => KeysPage::Looking,
            Some(false) => KeysPage::SuggestRecovery { password: false },
            None if easy_offered => KeysPage::TurnOn,
            None => KeysPage::SuggestRecovery { password: false },
        },
        Some(true) if !status.here => KeysPage::Bring {
            password: status.easy || status.needs_password,
            recovery: status.recovery,
        },
        Some(true) if status.recovery => KeysPage::Safe,
        Some(true) => KeysPage::SuggestRecovery {
            password: status.easy,
        },
    }
}

pub(super) fn spacer() -> AnyElement {
    div().flex_1().into_any_element()
}

pub(super) fn buttons(children: Vec<AnyElement>) -> AnyElement {
    let row: Div = div().flex().flex_wrap().items_center().gap(px(8.));
    row.children(children).into_any_element()
}

fn caption(text: String) -> AnyElement {
    div()
        .text_size(theme::caption_size())
        .text_color(theme::text_tertiary())
        .child(text)
        .into_any_element()
}

/// How well a password holds, in words; nothing typed says what is wanted.
pub(super) fn strength_line(typed: &str, name: &str) -> AnyElement {
    if typed.is_empty() {
        return caption("A few unrelated words make a good password.".to_owned());
    }
    let (color, text) = match password::strength(typed, name) {
        Strength::Weak => (theme::danger(), "Too easy to guess"),
        Strength::Fair => (theme::text_secondary(), "Good"),
        Strength::Strong => (theme::speaking(), "Strong"),
    };
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(theme::caption_size())
        .text_color(color)
        .child(icon(assets::LOCK, 12., color))
        .child(text)
        .into_any_element()
}

fn fingerprint_line(name: &'static str, value: String) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .text_size(theme::caption_size())
        .child(div().text_color(theme::text_tertiary()).child(name))
        .child(SharedString::from(value))
        .into_any_element()
}

fn tab_button(
    shell: &Shell,
    name: &'static str,
    which: Tab,
    current: Tab,
    cx: &Context<Shell>,
) -> AnyElement {
    crate::ui::chip(shell, name, name, which == current, cx)
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(AddInstance {
                step: Step::Account(account),
                error,
                busy: false,
                ..
            }) = &mut this.add_instance
            {
                account.tab = which;
                *error = None;
            }
            cx.notify();
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_client_core::key_backup::KeyStatus;

    fn page(status: KeyStatus, made: Option<bool>) -> KeysPage {
        keys_page(&status, made, true, true)
    }

    #[test]
    fn the_page_about_messages_says_what_is_true() {
        let there = KeyStatus {
            backup: Some(true),
            easy: true,
            here: true,
            ..KeyStatus::default()
        };
        assert_eq!(page(KeyStatus::default(), None), KeysPage::Looking);
        // A new account's copy is on its way: not "only this device can read them".
        let none = KeyStatus {
            backup: Some(false),
            ..KeyStatus::default()
        };
        assert_eq!(page(none, Some(true)), KeysPage::Looking);
        assert_eq!(
            page(none, Some(false)),
            KeysPage::SuggestRecovery { password: false }
        );
        assert_eq!(page(none, None), KeysPage::TurnOn);
        assert_eq!(keys_page(&none, None, false, false), KeysPage::Nothing);
        assert_eq!(
            page(there, Some(true)),
            KeysPage::SuggestRecovery { password: true }
        );
        let safe = KeyStatus {
            recovery: true,
            ..there
        };
        assert_eq!(page(safe, None), KeysPage::Safe);
        // Never offered to make a second key while the first one is what is missing here.
        let locked = KeyStatus {
            here: false,
            ..safe
        };
        assert_eq!(
            page(locked, None),
            KeysPage::Bring {
                password: true,
                recovery: true
            }
        );
    }
}
