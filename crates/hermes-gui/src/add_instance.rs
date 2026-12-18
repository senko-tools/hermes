//! Add instance / sign in / create account (PLAN.md section 15.4): address or invite link →
//! probe → certificate prompt if needed → instance preview with Sign in and Create account tabs.
//!
//! The network steps are plain async functions ([`probe`], [`preview`], [`submit`]), so tests can
//! call them directly.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnimationExt as _, AnyElement, Context, Entity, SharedString, Subscription, Window, div,
};
use hermes_client_core::address::{AddTarget, HostPort, InviteLink};
use hermes_client_core::proto::api::RegistrationMode;
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::Invite;
use hermes_client_core::{CertStatus, Core, CoreError, InstanceId, Probe};

use crate::modal::{dialog, error_line, heading, paragraph};
use crate::shell::Shell;
use crate::theme::{self, px};

pub struct AddInstance {
    pub step: Step,
    pub busy: bool,
    pub error: Option<String>,
    /// Filled into the username field (signing in again).
    username_hint: Option<String>,
    address: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    _inputs: Vec<Subscription>,
}

pub enum Step {
    Address,
    /// The certificate is unknown (TOFU) or changed.
    Fingerprint {
        probe: Box<Probe>,
        invite: Option<String>,
    },
    Account(Box<Account>),
}

impl Account {
    /// What a follow-up step of signing in needs (a two-factor code, restoring the account).
    fn sign_in(&self) -> crate::form::SignIn {
        crate::form::SignIn {
            host: self.host.clone(),
            username: self.username.trim().to_owned(),
            password: self.password.clone(),
            invite: self.invite.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub host: HostPort,
    pub name: String,
    pub description: String,
    pub registration: RegistrationMode,
    pub invite: Option<String>,
    pub preview: Option<Invite>,
    pub tab: Tab,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    SignIn,
    Register,
}

pub fn launch_instance(link: &str) -> Option<InstanceId> {
    parse_message_link(link)
        .map(|(inst, _, _)| inst)
        .or_else(|| {
            AddTarget::parse(link)
                .ok()
                .map(|target| target.host().display())
        })
}

/// `hermes://<instance>/channels/<channel>/<message>`, from "Copy link".
fn parse_message_link(link: &str) -> Option<(InstanceId, Id, Id)> {
    let rest = link.trim().strip_prefix("hermes://")?;
    let mut parts = rest.split('/');
    let inst = parts.next()?;
    if parts.next()? != "channels" {
        return None;
    }
    let channel = parts.next()?.parse::<u64>().ok()?;
    let message = parts.next()?.parse::<u64>().ok()?;
    Some((inst.to_owned(), Id(channel), Id(message)))
}

/// `submit` says this when the password was right and a code is still needed.
const NEEDS_CODE: &str = "two-factor code needed";
/// Followed by when the account goes for good (Unix milliseconds).
const PENDING_DELETION: &str = "account pending deletion:";

/// What a probe found.
#[derive(Debug, Clone, PartialEq)]
pub struct Probed {
    pub probe: Box<Probe>,
    pub invite: Option<String>,
    pub preview: Option<Invite>,
}

impl Account {
    /// Whether "Create account" can work: open registration, or any invite (the server
    /// decides whether a `closed` instance takes it; its setup invite always works).
    pub fn can_register(&self) -> bool {
        self.registration == RegistrationMode::Open || self.invite.is_some()
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.username.trim().is_empty() || self.password.is_empty() {
            return Err("Enter a username and a password.");
        }
        if self.tab == Tab::Register {
            let name = self.username.trim().to_lowercase();
            let valid = (2..=32).contains(&name.len())
                && name.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.'
                });
            if !valid {
                return Err("Usernames are 2–32 characters: letters, digits, _ and .");
            }
        }
        Ok(())
    }
}

impl AddInstance {
    /// Which dialog this is: every opening (and Back) makes new fields, so an answer to an
    /// earlier one is recognised and dropped.
    fn token(&self) -> gpui_kit::EntityId {
        self.address.entity_id()
    }
}

impl Shell {
    /// The add-instance dialog, if it is still the one `token` was taken from.
    fn add_instance_for(&mut self, token: gpui_kit::EntityId) -> Option<&mut AddInstance> {
        self.add_instance.as_mut().filter(|d| d.token() == token)
    }

    /// Starts the add-instance flow with an invite link or address (command line, a forwarded
    /// `hermes://` link) and goes on with it.
    pub fn open_link(&mut self, link: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((host, channel, message)) = parse_message_link(&link)
            && let Some(inst) = self.account_for_link(&host, channel)
        {
            self.jump_to(inst, channel, message, window, cx);
            return;
        }
        // An invite to a server one of my accounts is signed in to: join with it (a member
        // already just gets the server back) and open it, instead of offering a new account.
        if let Ok(invite) = hermes_client_core::address::InviteLink::parse(&link) {
            let on_host: Vec<InstanceId> = self
                .config
                .instances
                .iter()
                .filter(|e| e.url == invite.host)
                .map(|e| e.id.clone())
                .collect();
            let connected = |i: &InstanceId| {
                self.core.status(i) == hermes_client_core::gateway::ConnStatus::Connected
            };
            let account = self
                .default_account()
                .filter(|d| on_host.contains(d) && connected(d))
                .or_else(|| on_host.iter().find(|i| connected(i)).cloned());
            if let Some(inst) = account {
                let core = self.core.clone();
                let code = invite.code;
                let at = inst.clone();
                self.run(
                    cx,
                    async move { core.join_invite(&at, &code).await.map(|s| s.space.id) },
                    move |this, joined, window, cx| match joined {
                        Ok(space) => {
                            this.close_pages(cx);
                            this.select_space(inst, space, window, cx);
                        }
                        Err(err) => this.error(format!("Could not join: {err}"), cx),
                    },
                );
                return;
            }
        }
        self.open_add_instance(link, window, cx);
        self.submit_address(cx);
    }

    pub fn open_add_instance(
        &mut self,
        input: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let address = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder("hermes.example.com or https://…/invite/…");
            state.set_value(input, window, cx);
            state
        });
        let username = cx.new(|cx| InputState::new(window, cx).placeholder("Username"));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password")
                .masked(true)
        });
        let inputs = vec![
            cx.subscribe_in(&address, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_address(cx);
                }
            }),
            cx.subscribe_in(&username, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_account(cx);
                }
            }),
            cx.subscribe_in(&password, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_account(cx);
                }
            }),
        ];
        address.update(cx, |input, cx| input.focus(window, cx));
        self.cancel_closing("add-instance");
        self.add_instance = Some(AddInstance {
            step: Step::Address,
            busy: false,
            error: None,
            username_hint: None,
            address,
            username,
            password,
            _inputs: inputs,
        });
        cx.notify();
    }

    /// Signs in again to an instance that is logged out: probes it right away.
    pub fn sign_in(&mut self, inst: &InstanceId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.core.config().instance(inst).cloned() else {
            return;
        };
        self.open_add_instance(entry.url.display(), window, cx);
        if let Some(dialog) = &mut self.add_instance {
            dialog.username_hint = Some(entry.username);
        }
        self.submit_address(cx);
    }

    fn submit_address(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let input = dialog.address.read(cx).value().to_string();
        if dialog.busy || input.trim().is_empty() || !matches!(dialog.step, Step::Address) {
            return;
        }
        dialog.busy = true;
        dialog.error = None;
        let token = dialog.token();
        let core = self.core.clone();
        self.run(cx, probe(core, input), move |this, result, window, cx| {
            let Some(dialog) = this.add_instance_for(token) else {
                return;
            };
            dialog.busy = false;
            match result {
                Ok(probed) => {
                    let Probed {
                        probe,
                        invite,
                        preview,
                    } = probed;
                    match probe.cert {
                        CertStatus::Trusted | CertStatus::Pinned => {
                            this.show_account(&probe, invite, preview, window, cx);
                        }
                        CertStatus::Unknown | CertStatus::Changed { .. } => {
                            dialog.step = Step::Fingerprint { probe, invite };
                        }
                    }
                }
                Err(err) => dialog.error = Some(err),
            }
        });
        cx.notify();
    }

    /// Goes to the sign-in step, with the keyboard on the first empty field.
    fn show_account(
        &mut self,
        probe: &Probe,
        invite: Option<String>,
        preview: Option<Invite>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let hint = dialog.username_hint.clone();
        let mut account = Account {
            host: probe.host.clone(),
            name: probe.info.name.clone(),
            description: probe.info.description.clone(),
            registration: probe.info.registration_mode,
            tab: Tab::SignIn,
            invite,
            preview,
            username: String::new(),
            password: String::new(),
        };
        // Invite links start on "Create account" (section 15.4).
        if account.invite.is_some() && hint.is_none() && account.can_register() {
            account.tab = Tab::Register;
        }
        dialog.step = Step::Account(Box::new(account));
        dialog.error = None;
        let (username, password) = (dialog.username.clone(), dialog.password.clone());
        let focus = match hint {
            Some(name) => {
                username.update(cx, |input, cx| input.set_value(name, window, cx));
                password
            }
            None => username,
        };
        focus.update(cx, |input, cx| input.focus(window, cx));
    }

    fn trust_certificate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let Step::Fingerprint { probe, invite } = &dialog.step else {
            return;
        };
        let (probe, invite) = (probe.clone(), invite.clone());
        if let Err(err) = self.core.trust_fingerprint(&probe.host, probe.fingerprint) {
            dialog.error = Some(err.to_string());
            return;
        }
        if let Some(code) = invite.clone() {
            let core = self.core.clone();
            let host = probe.host.clone();
            let token = dialog.token();
            self.run(cx, preview(core, host, code), move |this, invite, _, _| {
                if let Some(AddInstance {
                    step: Step::Account(account),
                    ..
                }) = this.add_instance_for(token)
                {
                    account.preview = invite;
                }
            });
        }
        self.show_account(&probe, invite, None, window, cx);
        cx.notify();
    }

    fn submit_account(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let Step::Account(account) = &mut dialog.step else {
            return;
        };
        if dialog.busy {
            return;
        }
        account.username = dialog.username.read(cx).value().to_string();
        account.password = dialog.password.read(cx).value().to_string();
        if let Err(err) = account.validate() {
            dialog.error = Some(err.to_owned());
            cx.notify();
            return;
        }
        let account = (**account).clone();
        let retry = account.clone();
        dialog.busy = true;
        dialog.error = None;
        let token = dialog.token();
        let core = self.core.clone();
        self.run(
            cx,
            submit(core, account),
            move |this, result, window, cx| {
                let current = this.add_instance_for(token).is_some();
                match result {
                    Ok(inst) => {
                        // Signed in even if the dialog went Back meanwhile: what is left of it is
                        // done too, unless it is busy with something else.
                        if current || this.add_instance.as_ref().is_some_and(|d| !d.busy) {
                            this.close_later("add-instance", |s| s.add_instance = None, cx);
                        }
                        this.success(
                            format!("Signed in to {}", this.core.server_address(&inst)),
                            cx,
                        );
                    }
                    // Only for the dialog that asked: one left with Back dropped this sign-in.
                    Err(err) if err == NEEDS_CODE => {
                        if current {
                            this.close_later("add-instance", |s| s.add_instance = None, cx);
                            this.open_form_login_code(retry.sign_in(), false, window, cx);
                        }
                    }
                    Err(err) if err.starts_with(PENDING_DELETION) => {
                        if current {
                            let deletes_at = err[PENDING_DELETION.len()..].parse().unwrap_or(0);
                            this.close_later("add-instance", |s| s.add_instance = None, cx);
                            this.open_form_restore_account(retry.sign_in(), deletes_at, window, cx);
                        }
                    }
                    Err(err) => {
                        if let Some(dialog) = this.add_instance_for(token) {
                            dialog.busy = false;
                            dialog.error = Some(err);
                        }
                    }
                }
            },
        );
        cx.notify();
    }

    fn add_instance_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.add_instance else {
            return;
        };
        let input = match &dialog.step {
            Step::Address => return,
            Step::Fingerprint { probe, .. } => probe.host.display(),
            Step::Account(account) => account.host.display(),
        };
        self.open_add_instance(input, window, cx);
    }

    pub fn render_add_instance(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog_state = self.add_instance.as_ref()?;
        let busy = dialog_state.busy;
        let cancel = crate::ui::Button::new("add-cancel", "Cancel")
            .on_click(|this, _, cx| {
                this.close_later("add-instance", |s| s.add_instance = None, cx);
                cx.notify();
            })
            .render(self, cx);
        let back = crate::ui::Button::new("add-back", "Back")
            .on_click(|this, window, cx| this.add_instance_back(window, cx))
            .render(self, cx);
        let mut body: Vec<AnyElement> = Vec::new();
        let buttons = div().flex().items_center().gap(px(8.));
        let spacer = || div().flex_1();
        match &dialog_state.step {
            Step::Address => {
                body.push(heading("Add an account").into_any_element());
                body.push(paragraph("Paste an invite link or an address.").into_any_element());
                body.push(
                    crate::ui::TextField::new(&dialog_state.address)
                        .large()
                        .render(self, cx)
                        .into_any_element(),
                );
                body.extend(
                    dialog_state.error.clone().map(|e| {
                        error_line(self, "add-instance-error-0", e, cx).into_any_element()
                    }),
                );
                let go =
                    crate::ui::Button::new("add-go", if busy { "Connecting…" } else { "Continue" })
                        .primary()
                        .disabled(busy)
                        .on_click(|this, _, cx| this.submit_address(cx))
                        .render(self, cx);
                body.push(
                    buttons
                        .child(spacer())
                        .child(cancel)
                        .child(go)
                        .into_any_element(),
                );
            }
            Step::Fingerprint { probe, .. } => {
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
                body.extend(
                    dialog_state.error.clone().map(|e| {
                        error_line(self, "add-instance-error-1", e, cx).into_any_element()
                    }),
                );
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
                body.push(
                    buttons
                        .child(back)
                        .child(spacer())
                        .child(cancel)
                        .child(trust)
                        .into_any_element(),
                );
            }
            Step::Account(account) => {
                body.push(heading(account.name.clone()).into_any_element());
                if !account.description.is_empty() {
                    body.push(paragraph(account.description.clone()).into_any_element());
                }
                body.push(
                    div()
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child(account.host.display())
                        .into_any_element(),
                );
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
                let tab = account.tab;
                let can_register = account.can_register();
                body.push(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(tab_button(self, "Sign in", Tab::SignIn, tab, true, cx))
                        .child(tab_button(
                            self,
                            "Create account",
                            Tab::Register,
                            tab,
                            can_register,
                            cx,
                        ))
                        .into_any_element(),
                );
                body.push(
                    crate::ui::TextField::new(&dialog_state.username)
                        .large()
                        .render(self, cx)
                        .into_any_element(),
                );
                body.push(
                    crate::ui::TextField::new(&dialog_state.password)
                        .large()
                        .render(self, cx)
                        .into_any_element(),
                );
                if !can_register {
                    body.push(
                        div()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child("This address only accepts new accounts with an invite link.")
                            .into_any_element(),
                    );
                }
                // Several accounts on one address are fine (#100): say what signing in does.
                let typed = dialog_state.username.read(cx).value().trim().to_owned();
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
                    body.push(
                        div()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(note)
                            .into_any_element(),
                    );
                }
                body.extend(
                    dialog_state.error.clone().map(|e| {
                        error_line(self, "add-instance-error-2", e, cx).into_any_element()
                    }),
                );
                let go = crate::ui::Button::new(
                    "add-submit",
                    match (busy, tab) {
                        (true, _) => "Please wait…",
                        (false, Tab::SignIn) => "Sign in",
                        (false, Tab::Register) => "Create account",
                    },
                )
                .primary()
                .disabled(busy)
                .on_click(|this, _, cx| this.submit_account(cx))
                .render(self, cx);
                body.push(
                    buttons
                        .child(back)
                        .child(spacer())
                        .child(cancel)
                        .child(go)
                        .into_any_element(),
                );
            }
        }
        // Each step, and each tab of the account step, fades in where the last one was.
        let step = match &dialog_state.step {
            Step::Address => "address".to_owned(),
            Step::Fingerprint { .. } => "fingerprint".to_owned(),
            Step::Account(account) => format!("account-{:?}", account.tab),
        };
        Some(dialog(
            "add-instance",
            480.,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .children(body)
                .with_animation(
                    SharedString::from(format!("add-instance-{step}")),
                    gpui_kit::Animation::new(theme::fade()).with_easing(gpui_kit::ease_out_quint()),
                    |d, t| d.opacity(t),
                ),
        ))
    }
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
    enabled: bool,
    cx: &Context<Shell>,
) -> AnyElement {
    let chip = crate::ui::chip(shell, name, name, which == current, cx);
    if !enabled {
        return chip.opacity(0.5).cursor_default().into_any_element();
    }
    chip.on_click(cx.listener(move |this, _, _, cx| {
        if let Some(AddInstance {
            step: Step::Account(account),
            error,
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

/// Parses `input`, trusts an invite's `#fp=` for a new host (section 13), probes the server
/// and, for a trusted server, loads the invite preview.
pub async fn probe(core: Core, input: String) -> Result<Probed, String> {
    let target = AddTarget::parse(&input).map_err(|e| e.to_string())?;
    let (host, invite, fingerprint) = match target {
        AddTarget::Address(host) => (host, None, None),
        AddTarget::Invite(InviteLink {
            host,
            code,
            fingerprint,
        }) => (host, Some(code), fingerprint),
    };
    if let Some(fp) = fingerprint {
        core.trust_invite_fingerprint(&host, fp)?;
    }
    let probe = core
        .probe_instance(&host)
        .await
        .map_err(|e| format!("{}: {e}", host.display()))?;
    let preview = match (&probe.cert, &invite) {
        (CertStatus::Trusted | CertStatus::Pinned, Some(code)) => {
            preview(core, host, code.clone()).await
        }
        _ => None,
    };
    Ok(Probed {
        probe: Box::new(probe),
        invite,
        preview,
    })
}

/// The invite preview; `None` if it cannot be loaded (the invite may still work for joining).
pub async fn preview(core: Core, host: HostPort, code: String) -> Option<Invite> {
    match core.invite_preview(&host, &code).await {
        Ok(invite) => Some(invite),
        Err(err) => {
            tracing::warn!("invite preview: {err}");
            None
        }
    }
}

/// Signs in or creates the account. Signing in with an invite also joins its space.
pub async fn submit(core: Core, account: Account) -> Result<InstanceId, String> {
    let username = account.username.trim();
    let result = match account.tab {
        Tab::Register => {
            core.register(
                &account.host,
                username,
                &account.password,
                account.invite.as_deref(),
            )
            .await
        }
        Tab::SignIn => match core.login(&account.host, username, &account.password).await {
            Ok(inst) => match &account.invite {
                // Already a member, or the invite expired: signing in still worked.
                Some(code) => match core.join_invite(&inst, code).await {
                    Ok(_) | Err(CoreError::Rest(_)) => Ok(inst),
                    Err(e) => Err(e),
                },
                None => Ok(inst),
            },
            Err(CoreError::Rest(hermes_client_core::rest::Error::Api(api)))
                if api.code == hermes_client_core::proto::ErrorCode::TwoFactorRequired =>
            {
                return Err(NEEDS_CODE.to_owned());
            }
            Err(CoreError::Rest(hermes_client_core::rest::Error::Api(api)))
                if api.code == hermes_client_core::proto::ErrorCode::AccountPendingDeletion =>
            {
                return Err(format!(
                    "{PENDING_DELETION}{}",
                    api.deletes_at.unwrap_or_default()
                ));
            }
            Err(e) => Err(e),
        },
    };
    result.map_err(|e| e.to_string())
}
