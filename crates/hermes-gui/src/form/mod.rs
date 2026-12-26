//! A small dialog with a few fields (PLAN.md section 15.4): create space, create channel, edit
//! channel, ban, nickname, invite, profile. What happens on submit depends on its [`Purpose`].
//! Parts: `fields` (building them), `open` (each form), `submit`, `render`.

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, SharedString, Subscription, Window, div};
use hermes_client_core::proto::api::{
    BanRequest, CreateChannelRequest, CreateInviteRequest, UpdateChannelRequest,
    UpdateMemberRequest,
};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::ChannelKind;
use hermes_client_core::proto::permissions::Permissions;
use hermes_client_core::{CoreError, InstanceId};

use crate::modal::{dialog, error_line, heading, paragraph};
use crate::shell::Shell;
use crate::theme::{self, px};
use crate::ui::ButtonKind;

mod bots;
pub use bots::{NewBotKey, allowed_line, no_key_line, reads_line};
mod fields;
mod open;
mod render;
mod submit;
#[cfg(test)]
use submit::*;

/// Offered up to the server's longest slow mode.
const SLOWMODE: [(&str, u32); 10] = [
    ("Off", 0),
    ("5 seconds", 5),
    ("10 seconds", 10),
    ("30 seconds", 30),
    ("1 minute", 60),
    ("5 minutes", 300),
    ("15 minutes", 900),
    ("1 hour", 3600),
    ("2 hours", 7200),
    ("6 hours", 21600),
];

const BAN_LENGTH: [(&str, u32); 5] = [
    ("Until lifted", 0),
    ("1 hour", 1),
    ("1 day", 24),
    ("7 days", 168),
    ("30 days", 720),
];

/// Up to the server's longest.
const TIMEOUT_LENGTH: [(&str, u32); 5] = [
    ("10 minutes", 10 * 60),
    ("1 hour", 60 * 60),
    ("1 day", 24 * 60 * 60),
    ("7 days", 7 * 24 * 60 * 60),
    ("28 days", 28 * 24 * 60 * 60),
];

const AFK_AFTER: [(&str, u32); 5] = [
    ("5 minutes", 5),
    ("10 minutes", 10),
    ("15 minutes", 15),
    ("30 minutes", 30),
    ("1 hour", 60),
];

const BAN_DELETE: [(&str, u32); 4] = [
    ("Don't delete any", 0),
    ("From the last hour", 1),
    ("From the last 24 hours", 24),
    ("From the last 7 days", 168),
];

/// Offered up to the server's longest lifetime ("Never" is 0).
const INVITE_EXPIRY: [(&str, u64); 5] = [
    ("30 minutes", 30 * 60),
    ("1 day", 24 * 60 * 60),
    ("7 days", 7 * 24 * 60 * 60),
    ("30 days", 30 * 24 * 60 * 60),
    ("Never", 0),
];

const INVITE_USES: [(&str, u32); 5] = [
    ("No limit", 0),
    ("1 use", 1),
    ("5 uses", 5),
    ("10 uses", 10),
    ("25 uses", 25),
];

fn labels<T>(table: &[(&'static str, T)]) -> Vec<&'static str> {
    table.iter().map(|(l, _)| *l).collect()
}

/// The labels of `table` whose value is at most `max`, plus any 0 ("Off", "Never").
fn labels_up_to<T: Copy + PartialOrd + Default>(
    table: &[(&'static str, T)],
    max: T,
) -> Vec<&'static str> {
    table
        .iter()
        .filter(|(_, v)| *v <= max || *v == T::default())
        .map(|(l, _)| *l)
        .collect()
}

fn lookup<T: Copy>(table: &[(&'static str, T)], label: &str) -> Option<T> {
    table.iter().find(|(l, _)| *l == label).map(|(_, v)| *v)
}

/// What the form is for, with everything the submit needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    CreateSpace(InstanceId),
    /// Joining a server with an invite link (#17).
    JoinServer,
    /// A server to pick by name when adding an account (`[[servers]]`).
    AddKnownServer,
    /// A text or number setting of a plugin.
    PluginSetting {
        plugin: String,
        setting: hermes_plugins::manifest::Setting,
    },
    /// A text or voice channel, at the top level or in a category.
    CreateChannel {
        inst: InstanceId,
        space: Id,
        parent: Option<Id>,
        /// The roles of the "Allow …" checkboxes, in their order, as the form listed them.
        roles: Vec<Id>,
    },
    CreateCategory {
        inst: InstanceId,
        space: Id,
    },
    EditChannel {
        inst: InstanceId,
        channel: Id,
        /// The categories of the "Category" choice after "None", in their order, and the one
        /// the channel was in when the form opened.
        categories: Vec<Id>,
        parent: Option<Id>,
    },
    Ban {
        inst: InstanceId,
        space: Id,
        user: Id,
    },
    Timeout {
        inst: InstanceId,
        space: Id,
        user: Id,
    },
    /// What a picture in the message box shows.
    Describe {
        key: crate::shell::ChannelKey,
        upload: u64,
    },
    /// The voice channel for those who are away; the choices are none and then `channels`.
    Afk {
        inst: InstanceId,
        space: Id,
        channels: Vec<Id>,
    },
    Poll(crate::shell::ChannelKey),
    NewWebhook {
        inst: InstanceId,
        channel: Id,
    },
    DeleteWebhook {
        inst: InstanceId,
        channel: Id,
        webhook: Id,
    },
    NewBot(InstanceId),
    EditBot {
        inst: InstanceId,
        bot: Id,
    },
    NewBotKey {
        inst: InstanceId,
        bot: Id,
        name: String,
    },
    DeleteBot {
        inst: InstanceId,
        bot: Id,
    },
    /// Finding a bot by name, to add it to a server; then what it may do there.
    AddBot {
        inst: InstanceId,
        space: Id,
    },
    AllowBot {
        inst: InstanceId,
        space: Id,
        bot: Id,
    },
    /// Which channels a bot reads: each that is asked for, and whether it does now.
    BotReads {
        inst: InstanceId,
        bot: Id,
        channels: Vec<(Id, bool)>,
    },
    RemoveBot {
        inst: InstanceId,
        space: Id,
        bot: Id,
    },
    ServerSetting {
        inst: InstanceId,
        key: &'static str,
    },
    RenameEmoji {
        inst: InstanceId,
        space: Id,
        emoji: Id,
    },
    RemoveEmoji {
        inst: InstanceId,
        space: Id,
        emoji: Id,
    },
    Nickname {
        inst: InstanceId,
        space: Id,
        user: Id,
    },
    CreateInvite {
        inst: InstanceId,
        space: Id,
    },
    ChangePassword(InstanceId),
    /// My password opens my messages on every device ("Easy sign-in"), or no longer does.
    EasySignIn(InstanceId),
    EasySignInOff(InstanceId),
    /// A name for one of my signed-in devices (#81).
    RenameDevice {
        inst: InstanceId,
        session: Id,
    },
    LoginCode {
        sign_in: SignIn,
        /// Also restores an account waiting to be deleted (#87).
        restore: bool,
    },
    /// Signing in found the account waiting to be deleted (#87).
    RestoreAccount(SignIn),
    QuickReactions,
    /// Shows a channel's messages from the start of a day.
    JumpToDate {
        inst: InstanceId,
        channel: Id,
    },
    QuietHours,
    Keywords,
    Note {
        inst: InstanceId,
        user: Id,
    },
    LocalName {
        inst: InstanceId,
        user: Id,
    },
    TwoFactorBegin(InstanceId),
    TwoFactorConfirm(InstanceId),
    TwoFactorDisable(InstanceId),
    DeleteAccount(InstanceId),
    /// A new email address for my account; the code mailed to it; taking it off.
    Email(InstanceId),
    EmailCode(InstanceId),
    RemoveEmail(InstanceId),
    /// An admin tries out whether the server can send mail.
    TestEmail(InstanceId),
    /// Shows a server as several roles together (#96): the roles of the checkboxes, in order.
    ViewAsRoles {
        inst: InstanceId,
        space: Id,
        roles: Vec<Id>,
    },
    /// An instance owner deletes someone's account (#89).
    AdminDeleteUser {
        inst: InstanceId,
        user: Id,
        handle: String,
    },
    Report {
        inst: InstanceId,
        channel: Id,
        message: Id,
        excerpt: String,
    },
    ChangeUsername(InstanceId),
    AddFriend,
}

/// A sign-in that needs one more step: a two-factor code, or restoring the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignIn {
    pub host: hermes_client_core::address::HostPort,
    pub username: String,
    pub password: String,
    /// Joined once signed in.
    pub invite: Option<String>,
    /// The first account on this computer: Setup goes on to its first choices.
    pub first: bool,
}

pub enum Field {
    /// A day, typed or picked from a calendar.
    Date {
        label: String,
        hint: String,
        input: Entity<InputState>,
        /// The year and month the calendar shows.
        page: (i64, u32),
    },
    Text {
        label: String,
        hint: String,
        input: Entity<InputState>,
    },
    Choice {
        label: String,
        hint: String,
        options: Vec<String>,
        /// An index into `options` (two options may read the same, like two categories).
        selected: usize,
    },
    Check {
        label: String,
        hint: String,
        value: bool,
    },
}

pub struct Form {
    pub purpose: Purpose,
    pub title: String,
    pub text: String,
    pub fields: Vec<Field>,
    pub submit: &'static str,
    /// The fields after this check show only while it is ticked.
    pub gate: Option<usize>,
    /// The submit button is red (ban).
    pub danger: bool,
    pub busy: bool,
    /// Which submit it waits for ([`Shell::form_serial`]).
    pub serial: u64,
    pub error: Option<String>,
    _inputs: Vec<Subscription>,
}

impl Form {
    pub fn new(purpose: Purpose, title: impl Into<String>, submit: &'static str) -> Form {
        Form {
            purpose,
            title: title.into(),
            text: String::new(),
            gate: None,
            fields: Vec::new(),
            submit,
            danger: false,
            busy: false,
            serial: 0,
            error: None,
            _inputs: Vec::new(),
        }
    }

    pub fn text(mut self, text: impl Into<String>) -> Form {
        self.text = text.into();
        self
    }

    pub fn danger(mut self) -> Form {
        self.danger = true;
        self
    }

    /// The trimmed value of text field `i` (empty if it is not one).
    fn value(&self, i: usize, cx: &Context<Shell>) -> String {
        self.raw(i, cx).trim().to_owned()
    }

    /// The value of text field `i` as typed (passwords).
    fn raw(&self, i: usize, cx: &Context<Shell>) -> String {
        match self.fields.get(i) {
            Some(Field::Text { input, .. } | Field::Date { input, .. }) => {
                input.read(cx).value().to_string()
            }
            _ => String::new(),
        }
    }

    /// The selected option of choice field `i`.
    fn selected(&self, i: usize) -> &str {
        match self.fields.get(i) {
            Some(Field::Choice {
                options, selected, ..
            }) => options.get(*selected).map_or("", String::as_str),
            _ => "",
        }
    }

    /// Which option of choice field `i` is selected.
    fn selected_index(&self, i: usize) -> Option<usize> {
        match self.fields.get(i) {
            Some(Field::Choice { selected, .. }) => Some(*selected),
            _ => None,
        }
    }

    /// Whether field `i` shows, by [`Form::gate`].
    fn shows(&self, i: usize) -> bool {
        self.gate.is_none_or(|gate| i <= gate || self.checked(gate))
    }

    fn checked(&self, i: usize) -> bool {
        matches!(self.fields.get(i), Some(Field::Check { value: true, .. }))
    }

    fn required(&self, i: usize, what: &str, cx: &Context<Shell>) -> Result<String, String> {
        let value = self.value(i, cx);
        if value.is_empty() {
            Err(format!("Please enter {what}."))
        } else {
            Ok(value)
        }
    }
}

/// The edit form's choice for a channel outside every category.
const NO_CATEGORY: &str = "None";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_channel_names_are_slugged() {
        assert_eq!(channel_name("My  Cool Room", false), "my-cool-room");
        assert_eq!(channel_name(" -memes- ", false), "memes");
        assert_eq!(channel_name("Game Night", true), "Game Night");
        assert_eq!(lookup(&SLOWMODE, "1 minute"), Some(60));
        assert_eq!(lookup(&SLOWMODE, "nope"), None);
    }

    #[test]
    fn roles_show_only_for_a_private_channel() {
        let mut form = Form::new(Purpose::AddFriend, "t", "ok");
        for _ in 0..3 {
            form.fields.push(Field::Check {
                label: String::new(),
                hint: String::new(),
                value: false,
            });
        }
        assert!((0..3).all(|i| form.shows(i)));
        form.gate = Some(1);
        assert!(form.shows(0) && form.shows(1) && !form.shows(2));
        if let Field::Check { value, .. } = &mut form.fields[1] {
            *value = true;
        }
        assert!(form.shows(2));
    }

    #[test]
    fn choices_and_checks_map_back_to_ids() {
        let mut form = Form::new(Purpose::AddFriend, "t", "ok");
        for n in 0..5 {
            form.fields.push(Field::Check {
                label: format!("{n}"),
                hint: String::new(),
                value: n == 3 || n == 4,
            });
        }
        assert_eq!(ticked_roles(&form, &[Id(7), Id(8)]), [Id(7), Id(8)]);
        assert_eq!(ticked_roles(&form, &[Id(7)]), [Id(7)], "only listed roles");
        form.fields.push(Field::Choice {
            label: String::new(),
            hint: String::new(),
            // Two categories may have the same name.
            options: vec!["None".into(), "Games".into(), "Games".into()],
            selected: 2,
        });
        let categories = [Id(20), Id(21)];
        assert_eq!(form.selected(5), "Games");
        assert_eq!(
            chosen_category(form.selected_index(5), &categories),
            Some(Id(21))
        );
        assert_eq!(chosen_category(Some(0), &categories), None, "None");
        assert_eq!(chosen_category(Some(9), &categories), None);
    }
}
