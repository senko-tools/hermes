//! Setup: pick a server, sign in or create an account, decide what opens its messages, and a few
//! first choices. "Add an account" uses the same pages, without those last choices.
//!
//! Nothing is contacted before a server was chosen and "Continue" pressed. The network steps are
//! plain async functions ([`connect`]), so tests can call them directly.

mod connect;
mod email;
mod render;

pub use connect::{preview, probe, submit};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, Subscription, Window};
use hermes_client_core::address::{AddTarget, HostPort, InviteLink};
use hermes_client_core::password::{self, Strength};
use hermes_client_core::proto::api::{EmailMode, RegistrationMode};
use hermes_client_core::proto::compat::{features, has_feature};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::Invite;
use hermes_client_core::servers::{self, KnownServer};
use hermes_client_core::{CertStatus, InstanceId, Probe};

use crate::shell::Shell;

/// The `close_later` id of the dialog.
pub const DIALOG: &str = "add-instance";

pub struct AddInstance {
    pub step: Step,
    pub busy: bool,
    pub error: Option<String>,
    /// The very first account on this computer: the first choices come after it.
    first: bool,
    /// Servers to pick by name, and which one is; `None` is the address or link typed below.
    known: Vec<KnownServer>,
    chosen: Option<usize>,
    /// The account was made just now, with (or without) its password opening its messages.
    made: Option<bool>,
    /// "Skip" was pressed once on the recovery key: what that risks shows.
    skip_warned: bool,
    /// The microphone is being tried out.
    pub mic_test: bool,
    /// Filled into the username field (signing in again).
    username_hint: Option<String>,
    address: Entity<InputState>,
    invite: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    email: Entity<InputState>,
    /// The code of a mail.
    code: Entity<InputState>,
    /// The code of an authenticator, when a new password needs it too.
    totp: Entity<InputState>,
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
    /// A new account: whether its password also opens its messages.
    Messages(Box<Account>),
    /// A new account: its email address, where the server uses them. `sent`: to where the code
    /// went.
    Email {
        account: Box<Account>,
        sent: Option<String>,
    },
    /// The password is forgotten: a mailed code sets a new one.
    Reset {
        account: Box<Account>,
        sent: bool,
        needs_totp: bool,
    },
    /// Signed in: what opens the messages of this account elsewhere, or here.
    Keys(InstanceId),
    /// A few first choices, all of them also in the settings.
    Extras(InstanceId),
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
    /// The password also opens the messages ("Easy sign-in"), for a new account.
    pub easy: bool,
    /// Whether the server offers that choice.
    pub easy_offered: bool,
    /// Whether the server uses email.
    pub email_mode: EmailMode,
    /// The new account's address and the code mailed to it.
    pub email: Option<(String, String)>,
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
    /// What a follow-up step of signing in needs (a two-factor code, restoring the account).
    fn sign_in(&self, first: bool) -> crate::form::SignIn {
        crate::form::SignIn {
            host: self.host.clone(),
            username: self.username.trim().to_owned(),
            password: self.password.clone(),
            invite: self.invite.clone(),
            first,
        }
    }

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
            // The password locks the messages too, so a weak one is refused before anything
            // is sent.
            if self.easy_offered && password::strength(&self.password, &name) == Strength::Weak {
                return Err(password::TOO_WEAK);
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
        let first = self.config.instances.is_empty();
        let portable = self.core.paths().is_some_and(|p| p.portable);
        let known = servers::known(&self.config, portable);
        // A saved or typed address picks the server of that name, if it is one.
        let chosen = if input.trim().is_empty() {
            // Most people come with an invite; the first account here is asked for it first.
            (!known.is_empty() && !first).then_some(0)
        } else {
            match AddTarget::parse(&input) {
                Ok(AddTarget::Address(host)) => known.iter().position(|s| s.host == host),
                _ => None,
            }
        };
        let address = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder("hermes.example.com or https://…/invite/…");
            state.set_value(input, window, cx);
            state
        });
        let invite = cx.new(|cx| InputState::new(window, cx).placeholder("Invite link or code"));
        let username = cx.new(|cx| InputState::new(window, cx).placeholder("Username"));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password")
                .masked(true)
        });
        let email = cx.new(|cx| InputState::new(window, cx).placeholder("you@example.com"));
        let code = cx.new(|cx| InputState::new(window, cx).placeholder("Code from the mail"));
        let totp =
            cx.new(|cx| InputState::new(window, cx).placeholder("Code from your authenticator"));
        let inputs = vec![
            cx.subscribe_in(&address, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_address(cx);
                }
            }),
            cx.subscribe_in(&invite, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_invite(window, cx);
                }
            }),
            cx.subscribe_in(&username, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.setup_enter(cx);
                }
            }),
            cx.subscribe_in(&email, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.setup_enter(cx);
                }
            }),
            cx.subscribe_in(&code, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.setup_enter(cx);
                }
            }),
            cx.subscribe_in(&totp, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.setup_enter(cx);
                }
            }),
            // How strong the password is shows as it is typed.
            cx.subscribe_in(&password, window, |this, _, event, _, cx| match event {
                InputEvent::PressEnter { .. } => this.setup_enter(cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
        ];
        if chosen.is_none() {
            address.update(cx, |input, cx| input.focus(window, cx));
        }
        self.stop_setup_mic();
        self.cancel_closing(DIALOG);
        self.add_instance = Some(AddInstance {
            step: Step::Address,
            busy: false,
            error: None,
            first,
            known,
            chosen,
            made: None,
            skip_warned: false,
            mic_test: false,
            username_hint: None,
            address,
            invite,
            username,
            password,
            email,
            code,
            totp,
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
            dialog.first = false;
        }
        self.submit_address(cx);
    }

    fn submit_address(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let input = match dialog.chosen.and_then(|n| dialog.known.get(n)) {
            Some(server) => server.host.display(),
            None => dialog.address.read(cx).value().to_string(),
        };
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
            easy: true,
            easy_offered: has_feature(&probe.info.features, features::EASY_SIGN_IN),
            email_mode: probe.info.email,
            email: None,
        };
        // Invite links start on "Create account" (section 15.4).
        if hint.is_none() && account.can_register() && (account.invite.is_some() || dialog.first) {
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

    /// An invite for a server that takes new people only with one. A link to another server
    /// goes there instead.
    fn submit_invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let Step::Account(account) = &dialog.step else {
            return;
        };
        let text = dialog.invite.read(cx).value().trim().to_owned();
        if dialog.busy || text.is_empty() {
            return;
        }
        let code = match InviteLink::parse(&text) {
            Ok(link) if link.host != account.host => {
                let first = dialog.first;
                self.open_add_instance(text, window, cx);
                if let Some(dialog) = &mut self.add_instance {
                    dialog.first = first;
                }
                self.submit_address(cx);
                return;
            }
            Ok(link) => link.code,
            Err(_) if text.bytes().all(|b| b.is_ascii_alphanumeric()) => text,
            Err(_) => {
                dialog.error = Some("That is not an invite link or code.".into());
                cx.notify();
                return;
            }
        };
        dialog.busy = true;
        dialog.error = None;
        let (core, host, token) = (self.core.clone(), account.host.clone(), dialog.token());
        self.run(
            cx,
            preview(core, host, code.clone()),
            move |this, found, window, cx| {
                let Some(dialog) = this.add_instance_for(token) else {
                    return;
                };
                dialog.busy = false;
                let username = dialog.username.clone();
                match (&mut dialog.step, found) {
                    (Step::Account(account), Some(found)) => {
                        account.invite = Some(code);
                        account.preview = Some(found);
                        username.update(cx, |input, cx| input.focus(window, cx));
                    }
                    (_, None) => {
                        dialog.error = Some(
                            "This invite doesn't work: it may have expired. Ask for a new one."
                                .into(),
                        );
                    }
                    _ => {}
                }
            },
        );
        cx.notify();
    }

    /// The account page is filled in: a new account is asked first what opens its messages.
    fn submit_account(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let Step::Account(account) = &mut dialog.step else {
            return;
        };
        if dialog.busy || (account.tab == Tab::Register && !account.can_register()) {
            return;
        }
        account.username = dialog.username.read(cx).value().to_string();
        account.password = dialog.password.read(cx).value().to_string();
        if let Err(err) = account.validate() {
            dialog.error = Some(err.to_owned());
            cx.notify();
            return;
        }
        dialog.error = None;
        if account.tab == Tab::Register && account.easy_offered {
            dialog.step = Step::Messages(account.clone());
            cx.notify();
            return;
        }
        self.after_messages(cx);
    }

    /// Signs in, or creates the account.
    fn send_account(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let (Step::Account(account) | Step::Messages(account) | Step::Email { account, .. }) =
            &dialog.step
        else {
            return;
        };
        if dialog.busy {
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
                let first = this.add_instance.as_ref().is_some_and(|d| d.first);
                match result {
                    Ok(inst) => {
                        this.success(
                            format!("Signed in to {}", this.core.server_address(&inst)),
                            cx,
                        );
                        if current {
                            let made = (retry.tab == Tab::Register)
                                .then_some(retry.easy && retry.easy_offered);
                            if let Some(dialog) = &mut this.add_instance {
                                dialog.made = made;
                                dialog.busy = false;
                                dialog.step = Step::Keys(inst);
                            }
                        } else if this.add_instance.as_ref().is_some_and(|d| !d.busy) {
                            // Signed in even though the dialog went Back meanwhile: what is left
                            // of it is done too, unless it is busy with something else.
                            this.close_setup(cx);
                        }
                    }
                    // Only for the dialog that asked: one left with Back dropped this sign-in.
                    Err(err) if err == NEEDS_CODE => {
                        if current {
                            this.close_setup(cx);
                            this.open_form_login_code(retry.sign_in(first), false, window, cx);
                        }
                    }
                    Err(err) if err.starts_with(PENDING_DELETION) => {
                        if current {
                            let deletes_at = err[PENDING_DELETION.len()..].parse().unwrap_or(0);
                            this.close_setup(cx);
                            this.open_form_restore_account(
                                retry.sign_in(first),
                                deletes_at,
                                window,
                                cx,
                            );
                        }
                    }
                    Err(err) => {
                        if let Some(dialog) = this.add_instance_for(token) {
                            dialog.busy = false;
                            dialog.error = Some(err);
                            // A name that is taken or an invite that ran out is changed there; a
                            // wrong code where it was typed.
                            if !matches!(dialog.step, Step::Email { .. }) {
                                dialog.step = Step::Account(Box::new(retry));
                            }
                        }
                    }
                }
            },
        );
        cx.notify();
    }

    /// Goes on after a sign-in that ended in another dialog (a two-factor code, a restored
    /// account), or looks at an account again from the settings.
    pub fn open_setup_keys(
        &mut self,
        inst: InstanceId,
        first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_add_instance(String::new(), window, cx);
        if let Some(dialog) = &mut self.add_instance {
            dialog.first = first;
            dialog.step = Step::Keys(inst);
        }
        cx.notify();
    }

    /// "Skip" on the page about the messages: the first press says what that risks.
    fn setup_skip(&mut self, cx: &mut Context<Self>) {
        match &mut self.add_instance {
            Some(dialog) if !dialog.skip_warned => dialog.skip_warned = true,
            _ => return self.setup_after_keys(cx),
        }
        cx.notify();
    }

    /// Past the page about the messages: the first choices, or done.
    fn setup_after_keys(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        match &dialog.step {
            Step::Keys(inst) if dialog.first => dialog.step = Step::Extras(inst.clone()),
            _ => self.close_setup(cx),
        }
        cx.notify();
    }

    /// Closes Setup wherever it is; an account already made stays.
    pub fn close_setup(&mut self, cx: &mut Context<Self>) {
        self.stop_setup_mic();
        self.close_later(DIALOG, |s| s.add_instance = None, cx);
        cx.notify();
    }

    fn stop_setup_mic(&mut self) {
        if self.add_instance.as_ref().is_some_and(|d| d.mic_test) {
            self.set_setup_mic(false);
        }
    }

    /// Hearing myself, with the level shown.
    fn set_setup_mic(&mut self, on: bool) {
        if let Some(dialog) = &mut self.add_instance {
            dialog.mic_test = on;
            self.core.set_mic_test(on);
            self.core.set_level_meter(on);
        }
    }

    fn add_instance_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.add_instance else {
            return;
        };
        let input = match &dialog.step {
            Step::Address | Step::Keys(_) | Step::Extras(_) => return,
            Step::Messages(account) | Step::Email { account, .. } | Step::Reset { account, .. } => {
                dialog.step = Step::Account(account.clone());
                dialog.busy = false;
                dialog.error = None;
                cx.notify();
                return;
            }
            Step::Fingerprint { probe, .. } => probe.host.display(),
            Step::Account(account) => account.host.display(),
        };
        self.open_add_instance(input, window, cx);
    }
}
