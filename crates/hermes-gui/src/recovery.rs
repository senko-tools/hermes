//! Keeping my keys (docs/e2ee.md, "Keeping your keys"): setting up a recovery key, bringing my
//! keys to this device from another one or with that key, and answering another device of mine
//! that asks for them.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, SharedString, Subscription, Window, div};
use hermes_client_core::key_recovery::{KeyLinkView, LinkStage};
use hermes_client_core::proto::id::Id;
use hermes_client_core::{CoreError, InstanceId};

use crate::modal::{dialog, error_line, heading, paragraph};
use crate::shell::Shell;
use crate::theme::{self, px};

/// The `close_later` id of the dialog this device opened.
pub const DIALOG: &str = "recovery-dialog";
/// The `close_later` id of the prompt when another device asks for my keys.
pub const LINK_PROMPT: &str = "key-link-prompt";

/// A dialog about my keys, opened from Settings, Privacy.
pub enum RecoveryDialog {
    /// A new recovery key, shown once; the last group typed back turns it on.
    Setup {
        inst: InstanceId,
        key: SharedString,
        typed: Entity<InputState>,
        /// In place of a backup this device cannot open, after the person chose that.
        replace: bool,
        busy: bool,
        error: Option<String>,
        _events: Subscription,
    },
    /// The account has a recovery key already, made on another device: use that one, or lose
    /// what only its backup holds.
    Exists { inst: InstanceId },
    /// Typing my recovery key on this device to bring my keys here.
    Restore {
        inst: InstanceId,
        typed: Entity<InputState>,
        busy: bool,
        error: Option<String>,
        _events: Subscription,
    },
    /// Asking my other devices; `link` once the server took the request.
    Link {
        inst: InstanceId,
        link: Option<Id>,
        error: Option<String>,
    },
    /// Do I still have it? Typing how it ends shows that.
    Check {
        inst: InstanceId,
        typed: Entity<InputState>,
        error: Option<String>,
        _events: Subscription,
    },
    /// Turning the recovery key off, asked first.
    TurnOff { inst: InstanceId, busy: bool },
}

/// The last group of a recovery key, which is typed back to show it was kept.
fn last_group(key: &str) -> &str {
    key.rsplit('-').next().unwrap_or(key)
}

/// What a saved recovery key file says.
fn key_file(account: &str, key: &str) -> String {
    format!(
        "Hermes recovery key for {account}\r\n\r\n{key}\r\n\r\nIt opens a copy of your encryption \
         keys that your server keeps, so a new device can read your older messages. Anyone with \
         it and your password can too: keep it somewhere safe, away from your password.\r\n"
    )
}

impl Shell {
    fn recovery_input(
        &mut self,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let events = cx.subscribe_in(&input, window, |this, _, event, _, cx| match event {
            InputEvent::PressEnter { .. } => this.submit_recovery(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        (input, events)
    }

    fn show_recovery(&mut self, dialog: RecoveryDialog, cx: &mut Context<Self>) {
        self.cancel_closing(DIALOG);
        self.recovery = Some(dialog);
        cx.notify();
    }

    /// A new recovery key (or a new one in place of the old). When the account has one this
    /// device does not know, that comes first.
    pub fn open_recovery_setup(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let status = self.core.key_status(&inst);
        if status.backup == Some(true) && !status.here {
            // The password is the easier way in, where it works.
            if status.easy {
                self.open_form_easy_sign_in(inst, window, cx);
            } else {
                self.show_recovery(RecoveryDialog::Exists { inst }, cx);
            }
            return;
        }
        self.show_new_recovery_key(inst, false, window, cx);
    }

    fn show_new_recovery_key(
        &mut self,
        inst: InstanceId,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (typed, events) = self.recovery_input("Last 4 characters", window, cx);
        let key = SharedString::from(hermes_client_core::Core::new_recovery_key());
        self.show_recovery(
            RecoveryDialog::Setup {
                inst,
                key,
                typed,
                replace,
                busy: false,
                error: None,
                _events: events,
            },
            cx,
        );
    }

    pub fn open_recovery_restore(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (typed, events) = self.recovery_input("XXXX-XXXX-…", window, cx);
        self.show_recovery(
            RecoveryDialog::Restore {
                inst,
                typed,
                busy: false,
                error: None,
                _events: events,
            },
            cx,
        );
    }

    fn open_recovery_check(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (typed, events) = self.recovery_input("Last 4 characters", window, cx);
        self.show_recovery(
            RecoveryDialog::Check {
                inst,
                typed,
                error: None,
                _events: events,
            },
            cx,
        );
    }

    pub fn open_recovery_off(&mut self, inst: InstanceId, cx: &mut Context<Self>) {
        self.show_recovery(RecoveryDialog::TurnOff { inst, busy: false }, cx);
    }

    /// Asks my other devices for my keys, and shows how it goes.
    pub fn open_key_link(&mut self, inst: InstanceId, cx: &mut Context<Self>) {
        self.show_recovery(
            RecoveryDialog::Link {
                inst: inst.clone(),
                link: None,
                error: None,
            },
            cx,
        );
        let core = self.core.clone();
        self.run(
            cx,
            async move { core.ask_for_keys(&inst).await.map_err(|e| e.to_string()) },
            |this, result, _, cx| {
                if let Some(RecoveryDialog::Link { link, error, .. }) = &mut this.recovery {
                    match result {
                        Ok(id) => *link = Some(id),
                        Err(err) => *error = Some(err),
                    }
                }
                cx.notify();
            },
        );
    }

    /// Closes the dialog; a link still going is called off.
    pub fn close_recovery(&mut self, cx: &mut Context<Self>) {
        if let Some(RecoveryDialog::Link {
            inst,
            link: Some(id),
            ..
        }) = &self.recovery
        {
            let done = self
                .core
                .key_links(inst)
                .iter()
                .any(|l| l.id == *id && l.stage == LinkStage::Done);
            if !done {
                let (core, inst, id) = (self.core.clone(), inst.clone(), *id);
                self.run(
                    cx,
                    async move { core.cancel_key_link(&inst, id).await },
                    |_, _, _, _| {},
                );
            }
        }
        self.close_later(DIALOG, |s| s.recovery = None, cx);
        cx.notify();
    }

    fn submit_recovery(&mut self, cx: &mut Context<Self>) {
        match &mut self.recovery {
            Some(RecoveryDialog::Setup {
                inst,
                key,
                typed,
                replace,
                busy,
                error,
                ..
            }) => {
                if *busy {
                    return;
                }
                let back = typed.read(cx).value().trim().to_uppercase();
                if back != last_group(key) {
                    *error = Some("That is not how your key ends: check what you saved".into());
                    cx.notify();
                    return;
                }
                *busy = true;
                *error = None;
                let (core, inst, key) = (self.core.clone(), inst.clone(), key.to_string());
                let (replace, account) = (*replace, inst.clone());
                self.run(
                    cx,
                    async move {
                        if replace {
                            core.replace_recovery_key(&inst, &key).await
                        } else {
                            core.turn_on_recovery_key(&inst, &key).await
                        }
                    },
                    move |this, result, _, cx| match result {
                        // Made on another device since this one looked.
                        Err(CoreError::BackupExists) => {
                            this.show_recovery(RecoveryDialog::Exists { inst: account }, cx);
                        }
                        Ok(()) => {
                            this.close_later(DIALOG, |s| s.recovery = None, cx);
                            this.success("Recovery key on: your keys are backed up", cx);
                        }
                        Err(err) => {
                            if let Some(RecoveryDialog::Setup { busy, error, .. }) =
                                &mut this.recovery
                            {
                                *busy = false;
                                *error = Some(err.to_string());
                            }
                            cx.notify();
                        }
                    },
                );
            }
            Some(RecoveryDialog::Restore {
                inst,
                typed,
                busy,
                error,
                ..
            }) => {
                if *busy {
                    return;
                }
                *busy = true;
                *error = None;
                let text = typed.read(cx).value().to_string();
                let (core, inst) = (self.core.clone(), inst.clone());
                self.run(
                    cx,
                    async move {
                        core.restore_with_recovery_key(&inst, &text)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    |this, result, _, cx| match result {
                        Ok(_) => {
                            this.close_later(DIALOG, |s| s.recovery = None, cx);
                            this.success("Your keys are here: older messages open now", cx);
                        }
                        Err(err) => {
                            if let Some(RecoveryDialog::Restore { busy, error, .. }) =
                                &mut this.recovery
                            {
                                *busy = false;
                                *error = Some(err);
                            }
                            cx.notify();
                        }
                    },
                );
            }
            Some(RecoveryDialog::Check {
                inst, typed, error, ..
            }) => {
                let text = typed.read(cx).value().to_string();
                if self.core.check_recovery_end(inst, Some(&text)) {
                    self.close_later(DIALOG, |s| s.recovery = None, cx);
                    self.success("Good: that is still your recovery key", cx);
                } else {
                    *error = Some("Your recovery key doesn't end like that".into());
                }
            }
            Some(RecoveryDialog::TurnOff { inst, busy }) => {
                if *busy {
                    return;
                }
                *busy = true;
                let (core, inst) = (self.core.clone(), inst.clone());
                self.run(
                    cx,
                    async move {
                        core.turn_off_recovery_key(&inst)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    |this, result, _, cx| {
                        this.close_later(DIALOG, |s| s.recovery = None, cx);
                        match result {
                            Ok(()) => this.success("Recovery key off", cx),
                            Err(err) => this.error(format!("could not turn it off: {err}"), cx),
                        }
                    },
                );
            }
            Some(RecoveryDialog::Link { .. } | RecoveryDialog::Exists { .. }) | None => {}
        }
        cx.notify();
    }

    fn save_recovery_key(&mut self, inst: &InstanceId, key: SharedString, cx: &mut Context<Self>) {
        let contents = key_file(&self.core.account_label(inst), &key);
        let path = cx.prompt_for_new_path(
            &crate::open::downloads_dir(),
            Some("Hermes recovery key.txt"),
        );
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let saved = std::fs::write(&path, contents);
            let _ = this.update(cx, |this, cx| match saved {
                Ok(()) => this.success("Recovery key saved", cx),
                Err(err) => this.error(format!("could not save the recovery key: {err}"), cx),
            });
        })
        .detach();
    }

    pub fn render_recovery(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.recovery.as_ref()?;
        let cancel = |label: &'static str| {
            crate::ui::Button::new("recovery-cancel", label)
                .on_click(|this, _, cx| this.close_recovery(cx))
                .render(self, cx)
        };
        let buttons = |children: Vec<gpui_kit::Stateful<gpui_kit::Div>>| {
            div().flex().justify_end().gap(px(8.)).children(children)
        };
        let body = div().flex().flex_col().gap(px(14.));
        let body = match state {
            RecoveryDialog::Setup {
                inst,
                key,
                typed,
                busy,
                error,
                ..
            } => {
                let (copy_key, save_key, save_inst) = (key.to_string(), key.clone(), inst.clone());
                let ready = typed.read(cx).value().trim().len() >= 4;
                body.child(heading("Your recovery key"))
                    .child(paragraph(
                        "Keep it where you keep important papers, not with your password. With it, \
                         a new device reads your older messages even if all your devices are gone. \
                         Your server keeps a copy of your keys that only this key opens.",
                    ))
                    .child(
                        div()
                            .p(px(12.))
                            .rounded(theme::row_radius())
                            .bg(theme::raised())
                            .border_1()
                            .border_color(theme::border())
                            .font_family(theme::mono_font())
                            .text_size(theme::body_size())
                            .child(key.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                crate::ui::Button::new(
                                    "recovery-copy",
                                    self.copy_label("recovery-copy", "Copy"),
                                )
                                .small()
                                .on_click(move |this, _, cx| {
                                    this.copy_from(
                                        "recovery-copy",
                                        copy_key.clone(),
                                        "Recovery key",
                                        cx,
                                    );
                                })
                                .render(self, cx),
                            )
                            .child(
                                crate::ui::Button::new("recovery-save", "Save as file…")
                                    .small()
                                    .on_click(move |this, _, cx| {
                                        this.save_recovery_key(&save_inst, save_key.clone(), cx);
                                    })
                                    .render(self, cx),
                            ),
                    )
                    .child(paragraph(
                        "To check you kept it, type its last 4 characters.",
                    ))
                    .child(crate::ui::TextField::new(typed).large().render(self, cx))
                    .children(
                        error
                            .clone()
                            .map(|e| error_line(self, "recovery-error", e, cx)),
                    )
                    .child(buttons(vec![
                        cancel("Cancel"),
                        crate::ui::Button::new(
                            "recovery-on",
                            if *busy { "Please wait…" } else { "Turn on" },
                        )
                        .primary()
                        .enabled(ready && !busy)
                        .on_click(|this, _, cx| this.submit_recovery(cx))
                        .render(self, cx),
                    ]))
            }
            RecoveryDialog::Exists { inst } => {
                let (use_inst, replace_inst) = (inst.clone(), inst.clone());
                body.child(heading("You already have a recovery key"))
                    .child(paragraph(
                        "It was made on another of your devices. Enter it here, and your older \
                         messages open on this device too.",
                    ))
                    .child(paragraph(
                        "If you lost it, you can make a new one. The old backup is then deleted: \
                         messages that only it can open, and that none of your devices can, are \
                         lost for good.",
                    ))
                    .child(buttons(vec![
                        cancel("Cancel"),
                        crate::ui::Button::new("recovery-replace", "I lost it, make a new one")
                            .danger()
                            .on_click(move |this, window, cx| {
                                this.show_new_recovery_key(replace_inst.clone(), true, window, cx);
                            })
                            .render(self, cx),
                        crate::ui::Button::new("recovery-use", "Enter my key")
                            .primary()
                            .on_click(move |this, window, cx| {
                                this.open_recovery_restore(use_inst.clone(), window, cx);
                            })
                            .render(self, cx),
                    ]))
            }
            RecoveryDialog::Restore {
                typed, busy, error, ..
            } => body
                .child(heading("Use your recovery key"))
                .child(paragraph(
                    "Your older messages open on this device, and your backup follows it from \
                     now on.",
                ))
                .child(crate::ui::TextField::new(typed).large().render(self, cx))
                .children(
                    error
                        .clone()
                        .map(|e| error_line(self, "recovery-error", e, cx)),
                )
                .child(buttons(vec![
                    cancel("Cancel"),
                    crate::ui::Button::new(
                        "recovery-restore",
                        if *busy {
                            "Please wait…"
                        } else {
                            "Bring my keys"
                        },
                    )
                    .primary()
                    .enabled(!busy)
                    .on_click(|this, _, cx| this.submit_recovery(cx))
                    .render(self, cx),
                ])),
            RecoveryDialog::Check {
                inst, typed, error, ..
            } => {
                let lost = inst.clone();
                body.child(heading("Do you still have your recovery key?"))
                    .child(paragraph(
                        "Find it and type its last 4 characters. Better to notice now that it is \
                         gone, while this device can still make a new one.",
                    ))
                    .child(crate::ui::TextField::new(typed).large().render(self, cx))
                    .children(
                        error
                            .clone()
                            .map(|e| error_line(self, "recovery-error", e, cx)),
                    )
                    .child(buttons(vec![
                        cancel("Cancel"),
                        crate::ui::Button::new("recovery-lost", "I lost it, make a new one")
                            .on_click(move |this, window, cx| {
                                this.show_new_recovery_key(lost.clone(), false, window, cx);
                            })
                            .render(self, cx),
                        crate::ui::Button::new("recovery-check", "Check")
                            .primary()
                            .enabled(typed.read(cx).value().trim().len() >= 4)
                            .on_click(|this, _, cx| this.submit_recovery(cx))
                            .render(self, cx),
                    ]))
            }
            RecoveryDialog::TurnOff { inst, busy } => body
                .child(heading("Turn off your recovery key?"))
                .child(paragraph(if self.core.key_status(inst).easy {
                    "It then no longer opens your messages; your password still does. If you \
                     forget the password and lose your devices, your older messages can't be read \
                     anywhere."
                } else {
                    "The backup on your server is deleted. If you then lose all your devices, \
                     your older messages can't be read anywhere."
                }))
                .child(buttons(vec![
                    cancel("Cancel"),
                    crate::ui::Button::new(
                        "recovery-off",
                        if *busy { "Please wait…" } else { "Turn off" },
                    )
                    .danger()
                    .enabled(!busy)
                    .on_click(|this, _, cx| this.submit_recovery(cx))
                    .render(self, cx),
                ])),
            RecoveryDialog::Link { inst, link, error } => {
                let stage = link.and_then(|id| {
                    self.core
                        .key_links(inst)
                        .into_iter()
                        .find(|l| l.id == id)
                        .map(|l| l.stage)
                });
                let (text, number, done) = match (error, &stage) {
                    (Some(err), _) => (err.clone(), None, false),
                    (None, None) => ("Asking…".to_owned(), None, false),
                    (None, Some(LinkStage::Waiting | LinkStage::Working)) => (
                        "Open Hermes on another device where you are signed in: it asks whether \
                         to send your keys here."
                            .to_owned(),
                        None,
                        false,
                    ),
                    (None, Some(LinkStage::Compare { number })) => (
                        "Check that your other device shows this number, and say so there."
                            .to_owned(),
                        Some(number.clone()),
                        false,
                    ),
                    (None, Some(LinkStage::Done)) => (
                        "Your keys are here: older messages open now.".to_owned(),
                        None,
                        true,
                    ),
                    (None, Some(LinkStage::Failed(why))) => (why.clone(), None, false),
                };
                body.child(heading("Get keys from another device"))
                    .child(paragraph(text))
                    .children(number.map(big_number))
                    .child(buttons(vec![cancel(if done { "Close" } else { "Cancel" })]))
            }
        };
        Some(dialog(DIALOG, 460., body))
    }

    /// Another device of mine that asks for my keys, unless I set it aside.
    pub fn link_prompt(&self) -> Option<(InstanceId, KeyLinkView)> {
        self.core.instance_ids().into_iter().find_map(|inst| {
            let link = self.core.key_links(&inst).into_iter().find(|l| {
                !l.asking
                    && !self.links_set_aside.contains(&l.id)
                    && !matches!(l.stage, LinkStage::Done)
            })?;
            Some((inst, link))
        })
    }

    /// Sets the prompt aside; a link it was comparing is called off.
    pub fn close_link_prompt(&mut self, cx: &mut Context<Self>) {
        if let Some((inst, link)) = self.link_prompt() {
            self.links_set_aside.insert(link.id);
            if matches!(link.stage, LinkStage::Compare { .. }) {
                let core = self.core.clone();
                self.run(
                    cx,
                    async move { core.cancel_key_link(&inst, link.id).await },
                    |_, _, _, _| {},
                );
            }
        }
        cx.notify();
    }

    pub fn render_link_prompt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (inst, link) = self.link_prompt()?;
        let id = link.id;
        let account = if self.core.instance_ids().len() > 1 {
            format!(" ({})", self.core.account_label(&inst))
        } else {
            String::new()
        };
        let button =
            |label: &'static str| crate::ui::Button::new(format!("link-prompt-{label}"), label);
        let (text, number, actions) = match &link.stage {
            LinkStage::Waiting => (
                format!(
                    "A device that just signed in to your account{account} asks for your \
                     encryption keys, to read your older messages. If it isn't yours, set this \
                     aside and change your password."
                ),
                None,
                vec![
                    button("Set aside")
                        .on_click(|this, _, cx| this.close_link_prompt(cx))
                        .render(self, cx),
                    {
                        let inst = inst.clone();
                        button("Continue")
                            .primary()
                            .on_click(move |this, _, cx| {
                                let (core, inst) = (this.core.clone(), inst.clone());
                                this.run(
                                    cx,
                                    async move { core.answer_key_link(&inst, id).await },
                                    |this, result, _, cx| {
                                        if let Err(err) = result {
                                            this.error(format!("could not answer: {err}"), cx);
                                        }
                                    },
                                );
                            })
                            .render(self, cx)
                    },
                ],
            ),
            LinkStage::Working => (
                "Waiting for the other device…".to_owned(),
                None,
                vec![
                    button("Cancel")
                        .on_click(|this, _, cx| this.close_link_prompt(cx))
                        .render(self, cx),
                ],
            ),
            LinkStage::Compare { number } => (
                "Does the other device show the same number? Only then send your keys.".to_owned(),
                Some(number.clone()),
                vec![
                    button("They differ")
                        .danger()
                        .on_click(|this, _, cx| this.close_link_prompt(cx))
                        .render(self, cx),
                    {
                        let inst = inst.clone();
                        button("They match, send")
                            .primary()
                            .on_click(move |this, _, cx| {
                                let (core, inst) = (this.core.clone(), inst.clone());
                                this.run(
                                    cx,
                                    async move { core.confirm_key_link(&inst, id).await },
                                    |this, result, _, cx| match result {
                                        Ok(()) => this.success("Your keys were sent", cx),
                                        Err(err) => {
                                            this.error(format!("could not send them: {err}"), cx);
                                        }
                                    },
                                );
                            })
                            .render(self, cx)
                    },
                ],
            ),
            LinkStage::Failed(why) => (
                why.clone(),
                None,
                vec![
                    button("Close")
                        .on_click(|this, _, cx| this.close_link_prompt(cx))
                        .render(self, cx),
                ],
            ),
            LinkStage::Done => return None,
        };
        Some(dialog(
            LINK_PROMPT,
            460.,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(heading("Send your keys to a new device?"))
                .child(paragraph(text))
                .children(number.map(big_number))
                .child(div().flex().justify_end().gap(px(8.)).children(actions)),
        ))
    }
}

impl Shell {
    /// Once, in an encrypted DM while no recovery key is set up: a suggestion to set one up.
    pub fn render_recovery_suggestion(
        &self,
        inst: &InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dm = self
            .core
            .store()
            .instance(inst)
            .is_some_and(|s| s.dms.contains_key(&channel));
        if dm && self.core.recovery_check_due(inst) {
            return Some(self.render_recovery_check_card(inst, cx));
        }
        let show = dm
            && !self.config.privacy.recovery_suggested
            && self.core.channel_is_encrypted(inst, channel)
            && self.core.can_recover_keys(inst)
            && !self.core.recovery_key_on(inst);
        if !show {
            return None;
        }
        let answered = |this: &mut Shell, cx: &mut Context<Shell>| {
            this.set_config(|c| c.privacy.recovery_suggested = true, cx);
        };
        let setup_inst = inst.clone();
        let status = self.core.key_status(inst);
        // Made on another device: opening that is what helps here, never a second one.
        let made_elsewhere = status.backup == Some(true) && !status.here;
        let easy = if made_elsewhere {
            status.easy || status.needs_password
        } else {
            status.backup == Some(false) && self.core.has_easy_sign_in(inst)
        };
        let (text, go) = if made_elsewhere && easy {
            (
                "Your older messages can be opened here with your password.",
                "Enter password",
            )
        } else if easy {
            (
                "Only this device can read these messages. Turn on easy sign-in, and your password \
                 opens them on a new one too.",
                "Turn on",
            )
        } else if status.easy {
            (
                "Your password opens these messages on any device. A recovery key keeps them if \
                 you ever forget it.",
                "Set up",
            )
        } else if made_elsewhere {
            (
                "Your account has a recovery key. Enter it here to read your older messages on \
                 this device too.",
                "Enter it",
            )
        } else {
            (
                "Only your devices can read these messages. A recovery key keeps them readable \
                 if you lose this one.",
                "Set up",
            )
        };
        Some(
            suggestion_card(text)
                .child(
                    crate::ui::Button::new("recovery-suggest-later", "Not now")
                        .on_click(move |this, _, cx| answered(this, cx))
                        .render(self, cx),
                )
                .child(
                    crate::ui::Button::new("recovery-suggest-go", go)
                        .primary()
                        .on_click(move |this, window, cx| {
                            answered(this, cx);
                            if easy {
                                this.open_form_easy_sign_in(setup_inst.clone(), window, cx);
                            } else if made_elsewhere {
                                this.open_recovery_restore(setup_inst.clone(), window, cx);
                            } else {
                                this.open_recovery_setup(setup_inst.clone(), window, cx);
                            }
                        })
                        .render(self, cx),
                )
                .into_any_element(),
        )
    }
}

impl Shell {
    fn render_recovery_check_card(&self, inst: &InstanceId, cx: &mut Context<Self>) -> AnyElement {
        let (later, go) = (inst.clone(), inst.clone());
        suggestion_card("Do you still have your recovery key? A quick check takes a moment.")
            .child(
                crate::ui::Button::new("recovery-check-later", "Not now")
                    .on_click(move |this, _, cx| {
                        this.core.check_recovery_end(&later, None);
                        cx.notify();
                    })
                    .render(self, cx),
            )
            .child(
                crate::ui::Button::new("recovery-check-go", "Check")
                    .primary()
                    .on_click(move |this, window, cx| {
                        this.open_recovery_check(go.clone(), window, cx);
                    })
                    .render(self, cx),
            )
            .into_any_element()
    }
}

/// The card over the message box, to which the buttons are added.
fn suggestion_card(text: &'static str) -> gpui_kit::Div {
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
        .border_color(theme::border())
        .text_size(theme::secondary_size())
        .child(crate::assets::icon(
            crate::assets::LOCK,
            16.,
            theme::accent(),
        ))
        .child(div().flex_1().min_w(px(200.)).child(text))
}

/// The number both devices of a link show.
fn big_number(number: String) -> AnyElement {
    div()
        .self_center()
        .py(px(6.))
        .font_family(theme::mono_font())
        .text_size(theme::heading_size() * 1.6)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .child(number)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_typed_back_check_takes_the_last_group() {
        assert_eq!(last_group("ABCD-EFGH-1234"), "1234");
        let key = hermes_client_core::Core::new_recovery_key();
        assert_eq!(last_group(&key).len(), 4);
        assert!(key_file("alice", &key).contains(&key));
    }
}
