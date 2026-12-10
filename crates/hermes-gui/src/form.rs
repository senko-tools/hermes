//! A small dialog with a few fields (PLAN.md section 15.4): create space, create channel, edit
//! channel, ban, nickname, invite, profile. What happens on submit depends on its [`Purpose`].

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, SharedString, Subscription, Window, div};
use hermes_client_core::proto::api::{
    BanRequest, CreateChannelRequest, CreateInviteRequest, OverrideRequest, UpdateChannelRequest,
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
}

pub enum Field {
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
    /// The submit button is red (ban).
    pub danger: bool,
    pub busy: bool,
    pub error: Option<String>,
    _inputs: Vec<Subscription>,
}

impl Form {
    pub fn new(purpose: Purpose, title: impl Into<String>, submit: &'static str) -> Form {
        Form {
            purpose,
            title: title.into(),
            text: String::new(),
            fields: Vec::new(),
            submit,
            danger: false,
            busy: false,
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
            Some(Field::Text { input, .. }) => input.read(cx).value().to_string(),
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

/// Builds the fields of a form: text fields need the window.
struct Fields<'a, 'b> {
    form: Form,
    window: &'a mut Window,
    cx: &'a mut Context<'b, Shell>,
}

impl Fields<'_, '_> {
    fn text(self, label: &str, placeholder: &str, value: impl Into<String>) -> Self {
        self.input(label, "", placeholder, value.into(), false)
    }

    fn text_hint(
        self,
        label: &str,
        hint: &str,
        placeholder: &str,
        value: impl Into<String>,
    ) -> Self {
        self.input(label, hint, placeholder, value.into(), false)
    }

    fn password(self, label: &str) -> Self {
        self.input(label, "", "", String::new(), true)
    }

    fn input(
        mut self,
        label: &str,
        hint: &str,
        placeholder: &str,
        value: String,
        secure: bool,
    ) -> Self {
        let placeholder = placeholder.to_owned();
        let input = self.cx.new(|cx| {
            let mut state = InputState::new(self.window, cx)
                .placeholder(placeholder)
                .masked(secure);
            state.set_value(value, self.window, cx);
            state
        });
        let subscription = self.cx.subscribe_in(
            &input,
            self.window,
            |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.submit_form(window, cx),
                InputEvent::Change => {
                    if let Some(form) = &mut this.form {
                        form.error = None;
                    }
                }
                _ => {}
            },
        );
        self.form._inputs.push(subscription);
        self.form.fields.push(Field::Text {
            label: label.to_owned(),
            hint: hint.to_owned(),
            input,
        });
        self
    }

    fn choice(self, label: &str, hint: &str, options: &[&str], selected: &str) -> Self {
        let index = options.iter().position(|o| *o == selected).unwrap_or(0);
        self.choice_at(label, hint, options, index)
    }

    fn choice_at(mut self, label: &str, hint: &str, options: &[&str], selected: usize) -> Self {
        self.form.fields.push(Field::Choice {
            label: label.to_owned(),
            hint: hint.to_owned(),
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            selected,
        });
        self
    }

    fn check(mut self, label: &str, hint: &str, value: bool) -> Self {
        self.form.fields.push(Field::Check {
            label: label.to_owned(),
            hint: hint.to_owned(),
            value,
        });
        self
    }
}

/// The edit form's choice for a channel outside every category.
const NO_CATEGORY: &str = "None";

impl Shell {
    fn fields<'a, 'b>(
        form: Form,
        window: &'a mut Window,
        cx: &'a mut Context<'b, Shell>,
    ) -> Fields<'a, 'b> {
        Fields { form, window, cx }
    }

    pub fn open_form_create_space(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::CreateSpace(inst), "Create a server", "Create")
            .text("A server is a home for your group, with its own channels, roles and members.");
        self.close_later("form", |s| s.form = None, cx);
        let built = Self::fields(form, window, cx).text("Name", "e.g. Friends", "");
        self.finish(built);
    }

    /// Join a server with an invite someone sent: on the account it is for, or adding that
    /// account first.
    pub fn open_form_join_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = Form::new(Purpose::JoinServer, "Join a server", "Join")
            .text("Paste the invite link someone sent you.");
        self.close_later("form", |s| s.form = None, cx);
        let built = Self::fields(form, window, cx).text("Invite link", "https://…/invite/…", "");
        self.finish(built);
    }

    /// `Fields::open` needs the entity, which is being updated; this sets it directly.
    fn finish(&mut self, fields: Fields<'_, '_>) {
        let Fields { form, window, cx } = fields;
        if let Some(Field::Text { input, .. }) =
            form.fields.iter().find(|f| matches!(f, Field::Text { .. }))
        {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.cancel_closing("form");
        self.form = Some(form);
        cx.notify();
    }

    pub fn open_form_create_channel(
        &mut self,
        inst: InstanceId,
        space: Id,
        parent: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roles: Vec<(Id, String)> = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space))
                .map(|st| {
                    st.roles
                        .iter()
                        .filter(|r| !r.is_everyone())
                        .map(|r| (r.id, r.name.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let form = Form::new(
            Purpose::CreateChannel {
                inst,
                space,
                parent,
                roles: roles.iter().map(|(id, _)| *id).collect(),
            },
            "Create a channel",
            "Create",
        );
        let mut fields = Self::fields(form, window, cx)
            .text("Name", "e.g. general", "")
            .choice(
                "Kind",
                "Voice channels also have a text chat.",
                &["Text", "Voice"],
                "Text",
            )
            .check(
                "Private channel",
                "Only the roles you tick below (and administrators) can see it.",
                false,
            );
        for (_, role) in roles {
            fields = fields.check(&format!("Allow {role}"), "", false);
        }
        self.finish(fields);
    }

    pub fn open_form_create_category(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::CreateCategory { inst, space },
            "Create a category",
            "Create",
        )
        .text("Categories group channels in the sidebar. Drag channels onto it afterwards.");
        let fields = Self::fields(form, window, cx).text("Name", "e.g. Games", "");
        self.finish(fields);
    }

    /// The categories of the space `channel` is in: `(id, name)`, in their order.
    fn categories_of(&self, inst: &str, channel: Id) -> Vec<(Id, String)> {
        let store = self.core.store();
        let Some(s) = store.instance(inst) else {
            return Vec::new();
        };
        let Some(space) = s.space_of(channel) else {
            return Vec::new();
        };
        hermes_client_core::view::channel_tree(s, space)
            .into_iter()
            .filter(|c| c.kind == ChannelKind::Category)
            .map(|c| (c.id, c.name))
            .collect()
    }

    pub fn open_form_edit_channel(
        &mut self,
        inst: InstanceId,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.channel(channel).cloned())
        };
        let Some(c) = c else { return };
        let max_slowmode = self.limits(&inst).max_slowmode_secs;
        let title = match c.kind {
            ChannelKind::Category => "Edit category",
            ChannelKind::GroupDm => "Rename group",
            _ => "Edit channel",
        };
        let categories = if matches!(c.kind, ChannelKind::Text | ChannelKind::Voice) {
            self.categories_of(&inst, channel)
        } else {
            Vec::new()
        };
        let form = Form::new(
            Purpose::EditChannel {
                inst: inst.clone(),
                channel,
                categories: categories.iter().map(|(id, _)| *id).collect(),
                // As the choice shows it: a category I cannot see shows as "None", and leaving
                // that as it is must not take the channel out of it.
                parent: c
                    .parent_id
                    .filter(|p| categories.iter().any(|(id, _)| id == p)),
            },
            title,
            "Save",
        );
        let mut fields =
            Self::fields(form, window, cx).text("Name", "", c.name.clone().unwrap_or_default());
        if matches!(c.kind, ChannelKind::Text | ChannelKind::Voice) {
            let slow = SLOWMODE
                .iter()
                .find(|(_, v)| *v == c.slowmode_secs)
                .map_or("Off", |(l, _)| *l);
            fields = fields
                .text(
                    "Topic",
                    "What is this channel about?",
                    c.topic.clone().unwrap_or_default(),
                )
                .choice(
                    "Slow mode",
                    "How long members wait between messages.",
                    &labels_up_to(&SLOWMODE, max_slowmode.max(c.slowmode_secs)),
                    slow,
                );
        }
        if c.kind == ChannelKind::Voice {
            fields = fields
                .text_hint(
                    "User limit",
                    "People with Move members can always join.",
                    "0 = no limit",
                    c.user_limit.unwrap_or(0).to_string(),
                )
                .text(
                    "Bitrate (kbit/s)",
                    "64",
                    c.bitrate
                        .map_or_else(|| "64".to_owned(), |b| (b / 1000).to_string()),
                );
        }
        if matches!(c.kind, ChannelKind::Text | ChannelKind::Voice) {
            // Option 0 is "None", then the categories.
            let current = categories
                .iter()
                .position(|(id, _)| Some(*id) == c.parent_id)
                .map_or(0, |i| i + 1);
            let mut options = vec![NO_CATEGORY];
            options.extend(categories.iter().map(|(_, name)| name.as_str()));
            fields = fields.choice_at("Category", "The group it shows under.", &options, current);
        }
        self.finish(fields);
    }

    pub fn open_form_ban(
        &mut self,
        inst: InstanceId,
        space: Id,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = {
            let store = self.core.store();
            store
                .instance(&inst)
                .map(|s| s.display_name(Some(space), user))
                .unwrap_or_default()
        };
        let form = Form::new(
            Purpose::Ban { inst, space, user },
            format!("Ban {name}?"),
            "Ban",
        )
        .text("They are removed from the server and cannot rejoin until unbanned.")
        .danger();
        let fields = Self::fields(form, window, cx)
            .text("Reason (optional)", "Shown in the ban list", "")
            .choice(
                "Delete their recent messages",
                "",
                &labels(&BAN_DELETE),
                BAN_DELETE[0].0,
            )
            .choice("How long", "", &labels(&BAN_LENGTH), BAN_LENGTH[0].0);
        self.finish(fields);
    }

    pub fn open_form_nickname(
        &mut self,
        inst: InstanceId,
        space: Id,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.member(space, user))
                .and_then(|m| m.nickname.clone())
                .unwrap_or_default()
        };
        let form = Form::new(
            Purpose::Nickname { inst, space, user },
            "Change nickname",
            "Save",
        )
        .text("A nickname is only used in this server. Leave it empty to remove it.");
        let fields = Self::fields(form, window, cx).text("Nickname", "", current);
        self.finish(fields);
    }

    pub fn open_form_jump_to_date(
        &mut self,
        inst: InstanceId,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let today = hermes_client_core::time::format(
            hermes_client_core::now_ms(),
            "%Y-%m-%d",
            self.utc_offset,
        );
        let form = Form::new(
            Purpose::JumpToDate { inst, channel },
            "Jump to a date",
            "Go",
        )
        .text("The channel shows its messages from the start of that day.");
        let fields = Self::fields(form, window, cx).text_hint(
            "Date",
            "Year-month-day.",
            "2026-11-19",
            today,
        );
        self.finish(fields);
    }

    pub fn open_form_invite(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let limits = self.limits(&inst);
        let form = Form::new(
            Purpose::CreateInvite { inst, space },
            "Create an invite link",
            "Create and copy",
        );
        let offered = labels_up_to(&INVITE_EXPIRY, limits.invite_max_secs);
        // The server's own default when it is offered, else the longest offered below it.
        let default = INVITE_EXPIRY
            .iter()
            .filter(|(l, v)| *v != 0 && *v <= limits.invite_default_secs && offered.contains(l))
            .max_by_key(|(_, v)| *v)
            .map_or("Never", |(l, _)| *l);
        let fields = Self::fields(form, window, cx)
            .choice("Expires after", "", &offered, default)
            .choice("Max uses", "", &labels(&INVITE_USES), "No limit");
        self.finish(fields);
    }

    pub fn open_form_username(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.me.as_ref().map(|m| m.user.username.clone()))
                .unwrap_or_default()
        };
        let form = Form::new(Purpose::ChangeUsername(inst), "Change username", "Change").text(
            "Your display name stays as it is. The # number stays too, unless someone with the \
                 new name already has it.",
        );
        let fields = Self::fields(form, window, cx)
            .text("New username", "letters a-z, digits, _ and .", current)
            .password("Current password");
        self.finish(fields);
    }

    /// Asks for `name#1234`; with several instances, also which of them.
    pub fn open_form_add_friend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let instances = self.core.instance_ids();
        if instances.is_empty() {
            self.error("Add an account first", cx);
            return;
        }
        let form = Form::new(Purpose::AddFriend, "Add a friend", "Send request")
            .text("Ask them for their whole name: it is on their user panel, like name#1234.");
        let mut fields = Self::fields(form, window, cx).text("Name", "name#1234", "");
        if instances.len() > 1 {
            // Each account as its name and server (#100); the one in use first chosen.
            let labels: Vec<String> = instances
                .iter()
                .map(|i| self.core.account_label(i))
                .collect();
            let options: Vec<&str> = labels.iter().map(String::as_str).collect();
            let chosen = self
                .default_account()
                .and_then(|d| instances.iter().position(|i| *i == d))
                .unwrap_or(0);
            fields = fields.choice_at("As", "", &options, chosen);
        }
        self.finish(fields);
    }

    pub fn open_form_password(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::ChangePassword(inst), "Change password", "Change").text(
            "Your other devices are signed out afterwards, and can't read direct messages \
                 sent to you before they sign in again.",
        );
        let fields = Self::fields(form, window, cx)
            .password("Current password")
            .password("New password")
            .password("New password again");
        self.finish(fields);
    }

    pub fn open_form_quick_reactions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.config.buffer.quick_reactions.clone();
        let form = Form::new(Purpose::QuickReactions, "Quick reactions", "Save")
            .text("The reactions offered first, separated by spaces.");
        let fields = Self::fields(form, window, cx).text("Reactions", "", current);
        self.finish(fields);
    }

    pub fn open_form_quiet_hours(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (from, to) = (
            self.config.notifications.quiet_from.clone(),
            self.config.notifications.quiet_to.clone(),
        );
        let form = Form::new(Purpose::QuietHours, "Quiet hours", "Save")
            .text("No notifications between these times, like 22:00 and 07:00. Empty: none.");
        let fields = Self::fields(form, window, cx)
            .text("From", "22:00", from)
            .text("Until", "07:00", to);
        self.finish(fields);
    }

    pub fn open_form_keywords(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.config.notifications.keywords.clone();
        let form = Form::new(Purpose::Keywords, "Words that notify me", "Save")
            .text("Messages with these words notify like a mention. Separate them with spaces.");
        let fields = Self::fields(form, window, cx).text("Words", "", current);
        self.finish(fields);
    }

    pub fn open_form_note(
        &mut self,
        inst: InstanceId,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.core.note(&inst, user).unwrap_or_default();
        let form = Form::new(Purpose::Note { inst, user }, "Personal note", "Save")
            .text("Only you see this, and only on this device.");
        let fields = Self::fields(form, window, cx).text("Note", "", current);
        self.finish(fields);
    }

    pub fn open_form_rename_device(
        &mut self,
        inst: InstanceId,
        session: Id,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::RenameDevice { inst, session },
            "Name this device",
            "Save",
        )
        .text("Only you see it, in this list. Empty goes back to what the device says it is.");
        let fields = Self::fields(form, window, cx).text("Name", "Work laptop", current);
        self.finish(fields);
    }

    pub fn open_form_local_name(
        &mut self,
        inst: InstanceId,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.core.local_name(&inst, user).unwrap_or_default();
        let form = Form::new(
            Purpose::LocalName { inst, user },
            "Name them for me",
            "Save",
        )
        .text("Shown instead of their name, only to you. Empty goes back to theirs.");
        let fields = Self::fields(form, window, cx).text("Name", "", current);
        self.finish(fields);
    }

    pub fn open_form_login_code(
        &mut self,
        sign_in: SignIn,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let purpose = Purpose::LoginCode { sign_in, restore };
        let form = Form::new(purpose, "Two-factor login", "Sign in")
            .text("Enter the six digits your authenticator shows for this account.");
        let fields = Self::fields(form, window, cx).text("Code", "123456", "");
        self.finish(fields);
    }

    /// Asks whether to bring back an account that waits to be deleted on `deletes_at`.
    pub fn open_form_restore_account(
        &mut self,
        sign_in: SignIn,
        deletes_at: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let date = hermes_client_core::time::short_date(deletes_at, self.utc_offset);
        let purpose = Purpose::RestoreAccount(sign_in);
        let form = Form::new(purpose, "Restore your account?", "Restore").text(format!(
            "This account is scheduled for deletion on {date}. Restoring it brings back your \
             servers, roles and friends."
        ));
        let fields = Self::fields(form, window, cx);
        self.finish(fields);
    }

    pub fn open_form_two_factor_begin(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::TwoFactorBegin(inst),
            "Two-factor login",
            "Continue",
        )
        .text("Signing in will also need a code from an authenticator app.");
        let fields = Self::fields(form, window, cx).password("Your password");
        self.finish(fields);
    }

    fn open_form_two_factor_confirm(
        &mut self,
        inst: InstanceId,
        secret: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::TwoFactorConfirm(inst),
            "Add it to your authenticator",
            "Turn on",
        )
        .text(format!(
            "Add an account by hand with this key, then enter the code it shows. If you lose \
                 the authenticator, an administrator has to turn this off for you.\n\n{secret}"
        ));
        let fields = Self::fields(form, window, cx).text("Code", "123456", "");
        self.finish(fields);
    }

    pub fn open_form_two_factor_disable(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::TwoFactorDisable(inst),
            "Turn off two-factor login",
            "Turn off",
        )
        .danger();
        let fields = Self::fields(form, window, cx)
            .password("Your password")
            .text("Code from your authenticator", "123456", "");
        self.finish(fields);
    }

    pub fn open_form_delete_account(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match self.deletion_grace_days(&inst) {
            0 => "This cannot be undone. Your name, picture and devices go, and you leave every \
                  server. Servers you own have to be given away or deleted first."
                .to_owned(),
            days => format!(
                "You are signed out everywhere and others see a deactivated account. You can \
                 restore it by signing in within {}; after that it is gone for good. Servers \
                 you own have to be given away or deleted first.",
                if days == 1 {
                    "a day".to_owned()
                } else {
                    format!("{days} days")
                }
            ),
        };
        let form = Form::new(
            Purpose::DeleteAccount(inst),
            "Delete your account?",
            "Delete account",
        )
        .text(text)
        .danger();
        let fields = Self::fields(form, window, cx)
            .password("Your password")
            .check("Also delete all my messages", "", false);
        self.finish(fields);
    }

    /// Picks the roles to view a server as; `@everyone` is always counted.
    pub fn open_form_view_as_roles(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roles: Vec<(Id, String)> = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space))
                .map(|st| {
                    st.roles
                        .iter()
                        .filter(|r| !r.is_everyone())
                        .map(|r| (r.id, r.name.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let form = Form::new(
            Purpose::ViewAsRoles {
                inst,
                space,
                roles: roles.iter().map(|(id, _)| *id).collect(),
            },
            "View server as",
            "View",
        )
        .text(
            "See the server as someone with these roles (and @everyone) sees it. Only this \
             window changes, and nothing can be changed until you stop.",
        );
        let mut fields = Self::fields(form, window, cx);
        for (_, name) in &roles {
            fields = fields.check(name, "", false);
        }
        self.finish(fields);
    }

    /// `messages_go`: the server's config deletes the account's messages too.
    pub fn open_form_admin_delete_user(
        &mut self,
        inst: InstanceId,
        user: Id,
        handle: String,
        messages_go: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let days = self.deletion_grace_days(&inst);
        let messages = if messages_go {
            "Their messages are deleted too."
        } else {
            "Their messages stay, under a nameless account."
        };
        let text = if days == 0 {
            format!("This cannot be undone. {messages}")
        } else {
            format!(
                "They are signed out everywhere and can restore the account by signing in \
                 within {days} days, unless you delete it now. {messages}"
            )
        };
        let form = Form::new(
            Purpose::AdminDeleteUser {
                inst,
                user,
                handle: handle.clone(),
            },
            format!("Delete {handle}?"),
            "Delete account",
        )
        .text(text)
        .danger();
        let mut fields =
            Self::fields(form, window, cx).text("Type their name to confirm", &handle, "");
        if days > 0 {
            fields = fields.check("Delete now, without the grace period", "", false);
        }
        self.finish(fields);
    }

    pub fn open_form_report(
        &mut self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        excerpt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::Report {
                inst,
                channel,
                message,
                excerpt,
            },
            "Report this message",
            "Report",
        )
        .text("The moderators see your reason and the words of this message, even if it is encrypted.");
        let fields = Self::fields(form, window, cx).text("What is wrong with it?", "", "");
        self.finish(fields);
    }

    fn form_done(&mut self, result: Result<String, String>, cx: &mut Context<Self>) {
        match result {
            Ok(text) => {
                self.close_later("form", |s| s.form = None, cx);
                if !text.is_empty() {
                    self.info(text, cx);
                }
            }
            Err(err) => {
                if let Some(form) = &mut self.form {
                    form.busy = false;
                    form.error = Some(err);
                } else {
                    self.error(err, cx);
                }
            }
        }
        cx.notify();
    }

    pub fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.take() else { return };
        if form.busy {
            self.cancel_closing("form");
            self.form = Some(form);
            return;
        }
        let result = self.start_submit(&form, window, cx);
        self.cancel_closing("form");
        self.form = Some(form);
        let form = self.form.as_mut().expect("just put back");
        match result {
            Ok(()) => form.busy = true,
            Err(problem) => form.error = Some(problem),
        }
        cx.notify();
    }

    /// Starts the request of a submitted form, or says what to fix first.
    fn start_submit(
        &mut self,
        form: &Form,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let core = self.core.clone();
        match form.purpose.clone() {
            Purpose::JoinServer => {
                let text = form.required(0, "an invite link", cx)?;
                let link = hermes_client_core::address::InviteLink::parse(&text)
                    .map_err(|e| e.to_string())?;
                // Several accounts there (#100): the one in use, else one that is connected.
                let on_host: Vec<InstanceId> = self
                    .config
                    .instances
                    .iter()
                    .filter(|e| e.url == link.host)
                    .map(|e| e.id.clone())
                    .collect();
                let account = self
                    .default_account()
                    .filter(|d| on_host.contains(d))
                    .or_else(|| {
                        on_host
                            .iter()
                            .find(|i| {
                                self.core.status(i)
                                    == hermes_client_core::gateway::ConnStatus::Connected
                            })
                            .cloned()
                    })
                    .or_else(|| on_host.first().cloned());
                match account {
                    Some(inst) => {
                        let code = link.code.clone();
                        self.form_call(cx, async move {
                            let joined = core.join_invite(&inst, &code).await?;
                            Ok(format!("Joined {}", joined.space.name))
                        });
                    }
                    // An address without an account here yet: adding it joins too.
                    None => {
                        self.close_later("form", |s| s.form = None, cx);
                        self.run(cx, async {}, move |this, (), window, cx| {
                            this.open_add_instance(text.clone(), window, cx);
                        });
                    }
                }
            }
            Purpose::CreateSpace(inst) => {
                let name = form.required(0, "a name", cx)?;
                self.form_call(cx, async move {
                    let space = core.rest(&inst)?.create_space(&name).await?;
                    Ok(format!("Created {}", space.space.name))
                });
            }
            Purpose::CreateCategory { inst, space } => {
                let name = form.required(0, "a name", cx)?;
                self.form_call(cx, async move {
                    core.rest(&inst)?
                        .create_channel(
                            space,
                            &CreateChannelRequest {
                                kind: ChannelKind::Category,
                                name: name.clone(),
                                parent_id: None,
                                topic: None,
                                bitrate: None,
                                user_limit: None,
                            },
                        )
                        .await?;
                    Ok(format!("Created category {name}"))
                });
            }
            Purpose::CreateChannel {
                inst,
                space,
                parent,
                roles,
            } => {
                let voice = form.selected(1) == "Voice";
                let name = channel_name(&form.required(0, "a name", cx)?, voice);
                let kind = if voice {
                    ChannelKind::Voice
                } else {
                    ChannelKind::Text
                };
                let private = form.checked(2);
                // The roles ticked for a private channel: the checkboxes are the roles as the
                // form listed them, which roles added, removed or moved since cannot shift.
                let allowed = ticked_roles(form, &roles);
                self.form_call(cx, async move {
                    let rest = core.rest(&inst)?;
                    let channel = rest
                        .create_channel(
                            space,
                            &CreateChannelRequest {
                                kind,
                                name: name.clone(),
                                parent_id: parent,
                                topic: None,
                                bitrate: None,
                                user_limit: None,
                            },
                        )
                        .await?;
                    if private {
                        // @everyone has the space's ID.
                        rest.set_override(
                            channel.id,
                            space,
                            &OverrideRequest {
                                allow: Permissions::empty(),
                                deny: Permissions::VIEW_CHANNEL,
                            },
                        )
                        .await?;
                        for role in allowed {
                            rest.set_override(
                                channel.id,
                                role,
                                &OverrideRequest {
                                    allow: Permissions::VIEW_CHANNEL,
                                    deny: Permissions::empty(),
                                },
                            )
                            .await?;
                        }
                    }
                    Ok(format!(
                        "Created {}{name}",
                        if kind == ChannelKind::Voice { "" } else { "#" }
                    ))
                });
            }
            Purpose::EditChannel {
                inst,
                channel,
                categories,
                parent,
            } => {
                let kind = {
                    let store = self.core.store();
                    store
                        .instance(&inst)
                        .and_then(|s| s.channel(channel))
                        .map(|c| c.kind)
                };
                let kind = kind.ok_or("the channel is gone")?;
                let name = form.required(0, "a name", cx)?;
                let mut req = UpdateChannelRequest {
                    name: Some(if kind.is_private() || kind == ChannelKind::Category {
                        name
                    } else {
                        channel_name(&name, kind == ChannelKind::Voice)
                    }),
                    ..UpdateChannelRequest::default()
                };
                if matches!(kind, ChannelKind::Text | ChannelKind::Voice) {
                    let topic = form.value(1, cx);
                    req.topic = Some((!topic.is_empty()).then_some(topic));
                    req.slowmode_secs = lookup(&SLOWMODE, form.selected(2));
                }
                if kind == ChannelKind::Voice {
                    let limit: u32 = form
                        .value(3, cx)
                        .parse()
                        .map_err(|_| "the user limit must be a number (0 = no limit)")?;
                    req.user_limit = Some((limit > 0).then_some(limit));
                    let kbit: u32 = form
                        .value(4, cx)
                        .parse()
                        .map_err(|_| "the bitrate must be a number, like 64")?;
                    if !(8..=510).contains(&kbit) {
                        return Err("the bitrate must be between 8 and 510 kbit/s".into());
                    }
                    req.bitrate = Some(kbit * 1000);
                }
                if matches!(kind, ChannelKind::Text | ChannelKind::Voice) {
                    let at = if kind == ChannelKind::Voice { 5 } else { 3 };
                    // Sent only when it changed, so saving the topic does not move a channel
                    // someone else moved meanwhile.
                    let chosen = chosen_category(form.selected_index(at), &categories);
                    if chosen != parent {
                        let gone = chosen.is_some_and(|id| {
                            !self
                                .categories_of(&inst, channel)
                                .iter()
                                .any(|(c, _)| *c == id)
                        });
                        if gone {
                            return Err("That category was deleted: pick another.".into());
                        }
                        req.parent_id = Some(chosen);
                    }
                }
                self.form_call(cx, async move {
                    core.rest(&inst)?.update_channel(channel, &req).await?;
                    Ok("Saved".to_owned())
                });
            }
            Purpose::Ban { inst, space, user } => {
                let reason = form.value(0, cx);
                let req = BanRequest {
                    reason: (!reason.is_empty()).then_some(reason),
                    delete_messages_hours: lookup(&BAN_DELETE, form.selected(1)).filter(|h| *h > 0),
                    duration_hours: lookup(&BAN_LENGTH, form.selected(2)).filter(|h| *h > 0),
                };
                self.form_call(cx, async move {
                    core.rest(&inst)?.ban(space, user, &req).await?;
                    Ok("Banned".to_owned())
                });
            }
            Purpose::Nickname { inst, space, user } => {
                let nick = form.value(0, cx);
                let me = self.core.store().instance(&inst).and_then(|s| s.me_id()) == Some(user);
                let req = UpdateMemberRequest {
                    nickname: Some((!nick.is_empty()).then_some(nick)),
                    role_ids: None,
                };
                self.form_call(cx, async move {
                    core.rest(&inst)?
                        .update_member(space, (!me).then_some(user), &req)
                        .await?;
                    Ok("Nickname changed".to_owned())
                });
            }
            Purpose::CreateInvite { inst, space } => {
                let req = CreateInviteRequest {
                    expires_in_secs: lookup(&INVITE_EXPIRY, form.selected(0)),
                    max_uses: lookup(&INVITE_USES, form.selected(1)).filter(|n| *n > 0),
                };
                let target = inst.clone();
                self.run(
                    cx,
                    async move {
                        let invite = core.rest(&target)?.create_invite(space, &req).await?;
                        Ok::<_, CoreError>(core.invite_link(&target, &invite.code))
                    },
                    move |this, result, _, cx| match result {
                        Ok(Some(link)) => {
                            this.close_later("form", |s| s.form = None, cx);
                            this.copy(link, "Invite link", cx);
                            this.invite_created(inst, space, cx);
                        }
                        Ok(None) => this.form_done(Err("no such account".into()), cx),
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::RestoreAccount(sign_in) => {
                let SignIn {
                    host,
                    username,
                    password,
                    invite,
                } = sign_in.clone();
                self.run(
                    cx,
                    async move {
                        let inst = core
                            .sign_in(&host, &username, &password, None, true)
                            .await?;
                        if let Some(invite) = invite {
                            let _ = core.join_invite(&inst, &invite).await;
                        }
                        Ok::<_, CoreError>(inst)
                    },
                    move |this, result, window, cx| match result {
                        Ok(inst) => this.form_done(
                            Ok(format!(
                                "Account restored. Signed in to {}",
                                this.core.server_address(&inst)
                            )),
                            cx,
                        ),
                        Err(CoreError::Rest(hermes_client_core::rest::Error::Api(api)))
                            if api.code
                                == hermes_client_core::proto::ErrorCode::TwoFactorRequired =>
                        {
                            this.close_later("form", |s| s.form = None, cx);
                            this.open_form_login_code(sign_in, true, window, cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::LoginCode { sign_in, restore } => {
                let code = form.required(0, "the code", cx)?;
                let SignIn {
                    host,
                    username,
                    password,
                    invite,
                } = sign_in;
                self.form_call(cx, async move {
                    let inst = core
                        .sign_in(&host, &username, &password, Some(&code), restore)
                        .await?;
                    if let Some(invite) = invite {
                        let _ = core.join_invite(&inst, &invite).await;
                    }
                    Ok(format!("Signed in to {}", core.server_address(&inst)))
                });
            }
            Purpose::JumpToDate { inst, channel } => {
                let text = form.value(0, cx);
                let Some((start, _)) = hermes_client_core::time::parse_day(&text, self.utc_offset)
                else {
                    return Err("Write the date as year-month-day, like 2026-11-19.".into());
                };
                self.jump_to_time(inst.clone(), channel, start, cx);
                let done = format!("Messages from {}", text.trim());
                self.form_call(cx, async move { Ok(done) });
            }
            Purpose::QuickReactions => {
                let value = form.value(0, cx);
                self.set_config(|c| c.buffer.quick_reactions = value, cx);
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::QuietHours => {
                let (from, to) = (form.value(0, cx), form.value(1, cx));
                self.set_config(
                    |c| {
                        c.notifications.quiet_from = from;
                        c.notifications.quiet_to = to;
                    },
                    cx,
                );
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::Keywords => {
                let value = form.value(0, cx);
                self.set_config(|c| c.notifications.keywords = value, cx);
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::Note { inst, user } => {
                let text = form.value(0, cx);
                self.core.set_note(&inst, user, &text);
                cx.notify();
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::LocalName { inst, user } => {
                let name = form.value(0, cx);
                self.core.set_local_name(&inst, user, &name);
                cx.notify();
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::TwoFactorBegin(inst) => {
                let password = form.raw(0, cx);
                if password.is_empty() {
                    return Err("Your password is needed.".into());
                }
                let next = inst.clone();
                self.run(
                    cx,
                    async move {
                        core.rest(&inst)?
                            .two_factor_begin(password)
                            .await
                            .map_err(CoreError::from)
                    },
                    move |this, result: Result<_, CoreError>, window, cx| match result {
                        Ok(begun) => {
                            this.close_later("form", |s| s.form = None, cx);
                            this.open_form_two_factor_confirm(next, begun.secret, window, cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::TwoFactorConfirm(inst) => {
                let code = form.required(0, "the code", cx)?;
                self.form_call(cx, async move {
                    core.rest(&inst)?.two_factor_confirm(code).await?;
                    Ok("Two-factor login is on".to_owned())
                });
            }
            Purpose::TwoFactorDisable(inst) => {
                let password = form.raw(0, cx);
                let code = form.required(1, "the code", cx)?;
                self.form_call(cx, async move {
                    core.rest(&inst)?.two_factor_disable(password, code).await?;
                    Ok("Two-factor login is off".to_owned())
                });
            }
            Purpose::ViewAsRoles { inst, space, roles } => {
                let chosen: Vec<Id> = roles
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| form.checked(*i))
                    .map(|(_, id)| *id)
                    .collect();
                self.start_view_as(
                    inst,
                    space,
                    hermes_client_core::store::ViewAs::Roles(chosen),
                    window,
                    cx,
                );
                // Closes the form: what changed shows in the notice.
                self.form_call(cx, async { Ok(String::new()) });
            }
            Purpose::AdminDeleteUser { inst, user, handle } => {
                let typed = form.value(0, cx);
                if typed.trim_start_matches('@').to_lowercase() != handle.to_lowercase() {
                    return Err(format!("Type {handle} to confirm."));
                }
                let now = form.checked(1);
                self.run(
                    cx,
                    async move {
                        core.rest(&inst)?.admin_delete_user(user, now).await?;
                        Ok::<_, CoreError>(())
                    },
                    move |this, result, _, cx| match result {
                        Ok(()) => {
                            this.form_done(Ok(format!("{handle} is deleted")), cx);
                            this.load_admin(cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::DeleteAccount(inst) => {
                let password = form.raw(0, cx);
                if password.is_empty() {
                    return Err("Your password is needed.".into());
                }
                let delete_messages = form.checked(1);
                let done = match self.deletion_grace_days(&inst) {
                    0 => "Your account has been deleted".to_owned(),
                    days => format!(
                        "Your account will be deleted. Sign in within {days} days to restore it."
                    ),
                };
                self.form_call(cx, async move {
                    core.rest(&inst)?
                        .delete_account(password, delete_messages)
                        .await?;
                    core.remove_instance(&inst).await?;
                    Ok(done)
                });
            }
            Purpose::Report {
                inst,
                channel,
                message,
                excerpt,
            } => {
                let reason = form.required(0, "a reason", cx)?;
                self.form_call(cx, async move {
                    core.rest(&inst)?
                        .report(channel, message, reason, excerpt)
                        .await?;
                    Ok("Reported to the moderators".to_owned())
                });
            }
            Purpose::RenameDevice { inst, session } => {
                let name = form.value(0, cx);
                let patch = hermes_client_core::proto::api::SessionPatch {
                    label: Some((!name.is_empty()).then_some(name)),
                    device: None,
                };
                self.run(
                    cx,
                    async move {
                        core.rest(&inst)?.update_session(session, &patch).await?;
                        Ok::<(), CoreError>(())
                    },
                    |this, result, _, cx| {
                        let ok = result.is_ok();
                        this.form_done(
                            result
                                .map(|()| "Saved".to_owned())
                                .map_err(|e| e.to_string()),
                            cx,
                        );
                        if ok {
                            this.load_sessions(cx);
                        }
                    },
                );
            }
            Purpose::ChangePassword(inst) => {
                let (current, new, again) = (form.raw(0, cx), form.raw(1, cx), form.raw(2, cx));
                if current.is_empty() || new.is_empty() {
                    return Err("Please fill in both passwords.".into());
                }
                if new != again {
                    return Err("The new passwords are not the same.".into());
                }
                self.form_call(cx, async move {
                    core.rest(&inst)?
                        .change_password(&hermes_client_core::proto::api::ChangePasswordRequest {
                            current_password: current,
                            new_password: new,
                        })
                        .await?;
                    Ok("Password changed; other devices were signed out".to_owned())
                });
            }
            Purpose::ChangeUsername(inst) => {
                let username = form.required(0, "a username", cx)?;
                let current_password = form.raw(1, cx);
                if current_password.is_empty() {
                    return Err("Your password is needed to change the username.".into());
                }
                self.form_call(cx, async move {
                    let me = core
                        .rest(&inst)?
                        .change_username(&hermes_client_core::proto::api::ChangeUsernameRequest {
                            username,
                            current_password,
                        })
                        .await?;
                    Ok(format!("You are now {}", me.user.handle()))
                });
            }
            Purpose::AddFriend => {
                let handle = form.required(0, "a name", cx)?;
                let ids = self.core.instance_ids();
                let inst = form
                    .selected_index(1)
                    .and_then(|n| ids.get(n))
                    .or_else(|| ids.first())
                    .cloned()
                    .unwrap_or_default();
                self.form_call(cx, async move {
                    let added = core.rest(&inst)?.add_friend(&handle).await?;
                    Ok(match added.kind {
                        hermes_client_core::proto::models::RelationshipKind::Friend => {
                            format!("You and {} are friends", added.user.name())
                        }
                        _ => format!("Friend request sent to {}", added.user.handle()),
                    })
                });
            }
        }
        Ok(())
    }

    fn form_call(
        &self,
        cx: &mut Context<Self>,
        work: impl std::future::Future<Output = Result<String, CoreError>> + Send + 'static,
    ) {
        self.run(cx, work, |this, result, _, cx| {
            this.form_done(result.map_err(|e| e.to_string()), cx);
        });
    }

    pub fn render_form(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.form.as_ref()?;
        let mut content: Vec<AnyElement> = vec![heading(form.title.clone()).into_any_element()];
        if !form.text.is_empty() {
            content.push(paragraph(form.text.clone()).into_any_element());
        }
        for (i, field) in form.fields.iter().enumerate() {
            content.push(render_field(self, i, field, cx));
        }
        if let Some(error) = &form.error {
            content.push(error_line(self, "form-error", error.clone(), cx).into_any_element());
        }
        let cancel = crate::ui::button(
            self,
            "form-cancel",
            "Cancel",
            ButtonKind::Secondary,
            true,
            |this, _, cx| {
                this.close_later("form", |s| s.form = None, cx);
                cx.notify();
            },
            cx,
        );
        let label = if form.busy {
            "Please wait…"
        } else {
            form.submit
        };
        // While busy it says so and does nothing.
        let submit = crate::ui::button(
            self,
            "form-submit",
            label,
            if form.danger {
                ButtonKind::Danger
            } else {
                ButtonKind::Primary
            },
            !form.busy,
            |this, window, cx| this.submit_form(window, cx),
            cx,
        );
        content.push(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(cancel)
                .child(submit)
                .into_any_element(),
        );
        Some(dialog(
            "form",
            480.,
            div().flex().flex_col().gap(px(14.)).children(content),
        ))
    }
}

fn render_field(shell: &Shell, i: usize, field: &Field, cx: &mut Context<Shell>) -> AnyElement {
    let hint_line = |hint: &str| {
        (!hint.is_empty()).then(|| {
            div()
                .text_size(theme::caption_size())
                .text_color(theme::text_tertiary())
                .child(SharedString::from(hint.to_owned()))
        })
    };
    let name_line = |name: &str| {
        div()
            .text_size(theme::secondary_size())
            .text_color(theme::text_secondary())
            .child(SharedString::from(name.to_owned()))
    };
    let column = div().flex().flex_col().gap(px(6.));
    match field {
        Field::Text { label, hint, input } => crate::ui::TextField::new(input)
            .label(SharedString::from(label.clone()))
            .hint(SharedString::from(hint.clone()))
            .large()
            .render(shell, cx)
            .into_any_element(),
        Field::Choice {
            label,
            hint,
            options,
            selected,
        } => {
            let pick =
                move |this: &mut Shell, n: usize, _: &mut Window, cx: &mut Context<Shell>| {
                    if let Some(Field::Choice { selected, .. }) =
                        this.form.as_mut().and_then(|f| f.fields.get_mut(i))
                    {
                        *selected = n;
                    }
                    cx.notify();
                };
            // A few short ones side by side in a track; more stack as a radio list.
            let id = SharedString::from(format!("form-{i}"));
            let picker = if options.len() <= 4 {
                crate::ui::segmented(
                    shell,
                    id,
                    options
                        .iter()
                        .map(|o| crate::ui::Segment::new(o.clone()))
                        .collect(),
                    Some(*selected),
                    true,
                    pick,
                    cx,
                )
                .into_any_element()
            } else {
                crate::ui::radio_list(
                    shell,
                    id,
                    options
                        .iter()
                        .map(|o| (SharedString::from(o.clone()), None))
                        .collect(),
                    Some(*selected),
                    pick,
                    cx,
                )
                .into_any_element()
            };
            column
                .child(name_line(label))
                .child(div().flex().child(picker))
                .children(hint_line(hint))
                .into_any_element()
        }
        Field::Check { label, hint, value } => column
            .child(
                Checkbox::new(SharedString::from(format!("form-check-{i}")))
                    .cursor_pointer()
                    .label(SharedString::from(label.clone()))
                    .checked(*value)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        if let Some(Field::Check { value, .. }) =
                            this.form.as_mut().and_then(|f| f.fields.get_mut(i))
                        {
                            *value = *checked;
                        }
                        cx.notify();
                    })),
            )
            .children(hint_line(hint))
            .into_any_element(),
    }
}

/// The roles whose "Allow …" checkbox is ticked: checkbox `n` (field `3 + n`) is `roles[n]`.
fn ticked_roles(form: &Form, roles: &[Id]) -> Vec<Id> {
    roles
        .iter()
        .enumerate()
        .filter(|(n, _)| form.checked(3 + n))
        .map(|(_, id)| *id)
        .collect()
}

/// The category picked in the edit form: option 0 is "None", option `n` is `categories[n - 1]`.
fn chosen_category(selected: Option<usize>, categories: &[Id]) -> Option<Id> {
    selected
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| categories.get(n))
        .copied()
}

/// Text channel names are lowercase with dashes (`My Room` → `my-room`); voice channel names
/// keep their spelling.
pub fn channel_name(name: &str, voice: bool) -> String {
    if voice {
        return name.trim().to_owned();
    }
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_whitespace() || c == '-' {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out.trim_matches('-').to_owned()
}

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
