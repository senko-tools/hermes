//! Setup's two pages about email, on servers that use it: the address of a new account, and a
//! new password for someone who forgot theirs.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Window};
use hermes_client_core::proto::ErrorCode;
use hermes_client_core::proto::api::EmailMode;
use hermes_client_core::{CoreError, rest};

use super::render::{buttons, spacer, strength_line};
use super::{Account, AddInstance, Step, Tab};
use crate::modal::{heading, paragraph};
use crate::shell::Shell;
use crate::ui::{Button, TextField};

impl Shell {
    /// Enter in a field: what the page's main button does.
    pub(super) fn setup_enter(&mut self, cx: &mut Context<Self>) {
        match self.add_instance.as_ref().map(|d| &d.step) {
            Some(Step::Account(_)) => self.submit_account(cx),
            Some(Step::Email { sent: None, .. }) => self.mail_setup_code(cx),
            Some(Step::Email { .. }) => self.submit_email(cx),
            Some(Step::Reset { sent: false, .. }) => self.ask_reset(cx),
            Some(Step::Reset { .. }) => self.finish_reset(cx),
            _ => {}
        }
    }

    /// The account page and the one about the messages are done: a new account is asked for an
    /// address if the server uses them, and is made otherwise.
    pub(super) fn after_messages(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        if let Step::Account(account) | Step::Messages(account) = &dialog.step
            && account.tab == Tab::Register
            && account.email_mode != EmailMode::Off
        {
            let account = account.clone();
            dialog.step = Step::Email {
                account,
                sent: None,
            };
            dialog.error = None;
            cx.notify();
            return;
        }
        self.send_account(cx);
    }

    /// The keyboard goes to the address, once its page shows.
    pub(super) fn focus_setup_email(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = &self.add_instance
            && matches!(dialog.step, Step::Email { .. })
        {
            let email = dialog.email.clone();
            email.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Mails the code for the address of a new account.
    fn mail_setup_code(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let address = dialog.email.read(cx).value().trim().to_owned();
        let Step::Email { account, .. } = &dialog.step else {
            return;
        };
        if dialog.busy || address.is_empty() {
            return;
        }
        let (host, invite) = (account.host.clone(), account.invite.clone());
        let (core, token) = (self.core.clone(), dialog.token());
        dialog.busy = true;
        dialog.error = None;
        let to = address.clone();
        self.run(
            cx,
            async move { core.mail_register_code(&host, &to, invite.as_deref()).await },
            move |this, result, window, cx| {
                let Some(dialog) = this.add_instance_for(token) else {
                    return;
                };
                dialog.busy = false;
                let code = dialog.code.clone();
                match (&mut dialog.step, result) {
                    (Step::Email { sent, .. }, Ok(())) => {
                        *sent = Some(address);
                        code.update(cx, |input, cx| input.focus(window, cx));
                    }
                    (Step::Email { .. }, Err(err)) => dialog.error = Some(err.to_string()),
                    // Went back meanwhile.
                    _ => {}
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Makes the account with the address and its code.
    fn submit_email(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let code = dialog.code.read(cx).value().trim().to_owned();
        let Step::Email {
            account,
            sent: Some(address),
        } = &mut dialog.step
        else {
            return;
        };
        if dialog.busy {
            return;
        }
        if code.is_empty() {
            dialog.error = Some("Enter the code from the mail.".into());
            cx.notify();
            return;
        }
        account.email = Some((address.clone(), code));
        self.send_account(cx);
    }

    fn skip_email(&mut self, cx: &mut Context<Self>) {
        if let Some(AddInstance {
            step: Step::Email { account, .. },
            busy: false,
            ..
        }) = &mut self.add_instance
        {
            account.email = None;
            self.send_account(cx);
        }
    }

    /// Another address: the code of the last one is not asked for any more.
    fn change_setup_email(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.add_instance
            && let Step::Email { sent, .. } = &mut dialog.step
        {
            *sent = None;
            dialog.error = None;
        }
        cx.notify();
    }

    pub(super) fn setup_email(
        &self,
        state: &AddInstance,
        account: &Account,
        sent: Option<&str>,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let needed = account.email_mode == EmailMode::Required;
        let mut body = vec![heading("Your email address").into_any_element()];
        let action = |id: &'static str, label: &'static str| {
            Button::new(id, if state.busy { "Please wait…" } else { label })
                .primary()
                .disabled(state.busy)
                .on_click(|this, _, cx| this.setup_enter(cx))
                .render(self, cx)
                .into_any_element()
        };
        let mut row = vec![self.setup_back(cx), spacer()];
        match sent {
            None => {
                body.push(
                    paragraph(if needed {
                        "This server needs an address for every account. It is used only when you \
                         forget your password, and to tell you of new sign-ins. Only the people \
                         who run the server can see it."
                    } else {
                        "With an address you can set a new password if you forget yours, and you \
                         hear of new sign-ins. Only the people who run the server can see it. You \
                         can add one later too."
                    })
                    .into_any_element(),
                );
                body.push(field(self, &state.email, cx));
                if !needed {
                    row.push(
                        Button::new("setup-email-skip", "Skip")
                            .disabled(state.busy)
                            .on_click(|this, _, cx| this.skip_email(cx))
                            .render(self, cx)
                            .into_any_element(),
                    );
                }
                row.push(action("setup-email-send", "Send code"));
            }
            Some(address) => {
                body.push(
                    paragraph(format!(
                        "A code is on its way to {address}. It can take a minute, and it may be \
                         in the spam folder."
                    ))
                    .into_any_element(),
                );
                body.push(field(self, &state.code, cx));
                row.push(
                    Button::new("setup-email-other", "Another address")
                        .disabled(state.busy)
                        .on_click(|this, _, cx| this.change_setup_email(cx))
                        .render(self, cx)
                        .into_any_element(),
                );
                row.push(action("setup-email-create", "Create account"));
            }
        }
        body.extend(self.setup_error(state, cx));
        body.push(buttons(row));
        body
    }

    /// "Forgot your password?"
    pub(super) fn open_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let Step::Account(account) = &dialog.step else {
            return;
        };
        dialog.step = Step::Reset {
            account: account.clone(),
            sent: false,
            needs_totp: false,
        };
        dialog.error = None;
        for input in [&dialog.password, &dialog.code, &dialog.totp] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        dialog
            .username
            .clone()
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn ask_reset(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let login = dialog.username.read(cx).value().trim().to_owned();
        let Step::Reset { account, .. } = &dialog.step else {
            return;
        };
        if dialog.busy || login.is_empty() {
            return;
        }
        let (core, host, token) = (self.core.clone(), account.host.clone(), dialog.token());
        dialog.busy = true;
        dialog.error = None;
        self.run(
            cx,
            async move { core.ask_password_reset(&host, &login).await },
            move |this, result, window, cx| {
                let Some(dialog) = this.add_instance_for(token) else {
                    return;
                };
                dialog.busy = false;
                let code = dialog.code.clone();
                match (&mut dialog.step, result) {
                    (Step::Reset { sent, .. }, Ok(())) => {
                        *sent = true;
                        code.update(cx, |input, cx| input.focus(window, cx));
                    }
                    (Step::Reset { .. }, Err(err)) => dialog.error = Some(err.to_string()),
                    _ => {}
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Sets the new password and signs in with it.
    fn finish_reset(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let value = |input: &gpui_kit::Entity<gpui_kit::component::input::InputState>,
                     cx: &Context<Self>| { input.read(cx).value().to_string() };
        let code = value(&dialog.code, cx);
        let password = value(&dialog.password, cx);
        let totp = value(&dialog.totp, cx);
        let Step::Reset {
            account,
            needs_totp,
            ..
        } = &dialog.step
        else {
            return;
        };
        if dialog.busy {
            return;
        }
        if code.trim().is_empty() || password.is_empty() {
            dialog.error = Some("Enter the code from the mail and a new password.".into());
            cx.notify();
            return;
        }
        let totp = needs_totp.then_some(totp);
        let (core, host, token) = (self.core.clone(), account.host.clone(), dialog.token());
        dialog.busy = true;
        dialog.error = None;
        self.run(
            cx,
            async move {
                core.finish_password_reset(&host, &code, &password, totp.as_deref())
                    .await
            },
            move |this, result, window, cx| {
                let Some(dialog) = this.add_instance_for(token) else {
                    return;
                };
                dialog.busy = false;
                let (username, second) = (dialog.username.clone(), dialog.totp.clone());
                let Step::Reset {
                    account,
                    needs_totp,
                    ..
                } = &mut dialog.step
                else {
                    return;
                };
                match result {
                    Ok(name) => {
                        dialog.step = Step::Account(account.clone());
                        username.update(cx, |input, cx| input.set_value(name, window, cx));
                        this.success("Your new password is set", cx);
                        this.submit_account(cx);
                    }
                    Err(CoreError::Rest(rest::Error::Api(api)))
                        if api.code == ErrorCode::TwoFactorRequired =>
                    {
                        *needs_totp = true;
                        second.update(cx, |input, cx| input.focus(window, cx));
                    }
                    Err(err) => dialog.error = Some(err.to_string()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn setup_reset(
        &self,
        state: &AddInstance,
        sent: bool,
        needs_totp: bool,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut body = vec![heading("A new password").into_any_element()];
        if sent {
            body.push(
                paragraph(
                    "If this account has an email address, a code is on its way there. No mail? \
                     Then ask whoever runs the server for a new password.",
                )
                .into_any_element(),
            );
            body.push(field(self, &state.code, cx));
            body.push(field(self, &state.password, cx));
            body.push(strength_line(&state.password.read(cx).value(), ""));
            if needs_totp {
                body.push(field(self, &state.totp, cx));
            }
            body.push(
                paragraph(
                    "All your devices are signed out. Older messages then open with your recovery \
                     key, or once you sign in again on a device that has them.",
                )
                .into_any_element(),
            );
        } else {
            body.push(
                paragraph("Enter your name or your email address. You get a code by mail.")
                    .into_any_element(),
            );
            body.push(field(self, &state.username, cx));
        }
        body.extend(self.setup_error(state, cx));
        let label = match (state.busy, sent) {
            (true, _) => "Please wait…",
            (false, false) => "Send code",
            (false, true) => "Set password",
        };
        let go = Button::new("setup-reset", label)
            .primary()
            .disabled(state.busy)
            .on_click(|this, _, cx| this.setup_enter(cx))
            .render(self, cx);
        body.push(buttons(vec![
            self.setup_back(cx),
            spacer(),
            self.setup_cancel("Cancel", cx),
            go.into_any_element(),
        ]));
        body
    }
}

fn field(
    shell: &Shell,
    input: &gpui_kit::Entity<gpui_kit::component::input::InputState>,
    cx: &Context<Shell>,
) -> AnyElement {
    TextField::new(input)
        .large()
        .render(shell, cx)
        .into_any_element()
}
