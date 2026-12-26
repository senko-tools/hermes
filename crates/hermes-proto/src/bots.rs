//! Bots (docs/bots.md): accounts that programs run. What people send them is sealed to the bot's
//! key ([`crate::e2ee`]), so the server passes on who used which bot and where, not what for.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::api::UpdateMeRequest;
use crate::e2ee::{
    Envelope, EpochCheck, Letterbox, RegisterDeviceRequest, SealedChannelKey, SignedLetterbox,
};
use crate::id::Id;
use crate::models::{ChannelKind, Mentions, Message, User};
use crate::permissions::Permissions;

/// What a bot can be allowed in a server. Never more than whoever added it has.
pub const GRANTABLE: Permissions = Permissions::SEND_MESSAGES
    .union(Permissions::KICK_MEMBERS)
    .union(Permissions::BAN_MEMBERS)
    .union(Permissions::MANAGE_MESSAGES);

pub const MAX_COMMANDS: usize = 100;
pub const MAX_OPTIONS: usize = 10;
pub const MAX_CHOICES: usize = 25;
pub const COMMAND_NAME_CHARS: usize = 32;
pub const DESCRIPTION_CHARS: usize = 100;
/// The longest call or private answer, sealed and serialized.
pub const MAX_MAIL_BYTES: usize = 64 * 1024;
/// How long a bot may answer a call, and how often.
pub const CALL_TTL_MS: i64 = 15 * 60 * 1000;
pub const REPLIES_PER_CALL: u32 = 20;
/// Buttons, links and lists under a message.
pub const MAX_CONTROLS: usize = 25;
pub const LABEL_CHARS: usize = 80;
/// The longest ID of a control, and the longest value of a choice.
pub const CONTROL_ID_BYTES: usize = 100;
const LINK_BYTES: usize = 2048;

/// What an option of a command takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionKind {
    Number,
    YesNo,
    /// One of [`CommandOption::choices`].
    Choice,
    /// Someone in the chat, as a [`Person`].
    User,
    /// Also any kind from a newer server.
    #[default]
    #[serde(other)]
    Text,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOption {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default)]
    pub kind: OptionKind,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<CommandOption>,
}

/// Someone named in an option, as the asker's app knows them. Only the ID says who it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub id: Id,
    pub name: String,
    pub username: String,
}

// ---- under a message -------------------------------------------------------------------------

/// Something to press under a bot's message. It is inside the message's envelope, and apps draw
/// it themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Control {
    Button {
        id: String,
        label: String,
        #[serde(default)]
        style: ButtonStyle,
    },
    /// Opens a page. Apps show where it leads before they do.
    Link { label: String, url: String },
    /// A list to choose one from.
    Choice {
        id: String,
        label: String,
        choices: Vec<String>,
    },
    /// From a newer bot.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    Primary,
    Danger,
    #[default]
    #[serde(other)]
    Normal,
}

/// What is wrong with the controls of a message, in words for whoever writes the bot. Apps show
/// none of them when something is.
pub fn check_controls(controls: &[Control]) -> Result<(), String> {
    fn label(text: &str) -> Result<(), String> {
        let count = text.chars().count();
        if text.trim().is_empty() || count > LABEL_CHARS || text.chars().any(misleads) {
            return Err(format!(
                "a label has 1 to {LABEL_CHARS} characters, on one line"
            ));
        }
        Ok(())
    }
    if controls.len() > MAX_CONTROLS {
        return Err(format!("a message has at most {MAX_CONTROLS} buttons"));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut id = |id: &str| {
        if id.is_empty() || id.len() > CONTROL_ID_BYTES {
            return Err(format!(
                "the ID of a button has 1 to {CONTROL_ID_BYTES} bytes"
            ));
        }
        match seen.insert(id.to_owned()) {
            true => Ok(()),
            false => Err(format!("two buttons have the ID \"{id}\"")),
        }
    };
    for control in controls {
        match control {
            Control::Button {
                id: name,
                label: text,
                ..
            } => {
                id(name)?;
                label(text)?;
            }
            Control::Link { label: text, url } => {
                label(text)?;
                let web = url.starts_with("https://") || url.starts_with("http://");
                if !web || url.len() > LINK_BYTES || !url.bytes().all(|b| b.is_ascii_graphic()) {
                    return Err("a link starts with https:// and has no spaces".into());
                }
            }
            Control::Choice {
                id: name,
                label: text,
                choices,
            } => {
                id(name)?;
                label(text)?;
                if choices.is_empty() || choices.len() > MAX_CHOICES {
                    return Err(format!("a list has 1 to {MAX_CHOICES} choices"));
                }
                choices.iter().try_for_each(|c| label(c))?;
            }
            Control::Unknown => {}
        }
    }
    Ok(())
}

/// Characters that would make a text read as something else: line breaks, and invisible ones that
/// turn or hide what follows.
fn misleads(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Whether a command or an option can be called this: `a` to `z`, digits, `-` and `_`.
pub fn valid_name(name: &str) -> bool {
    (1..=COMMAND_NAME_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// What is wrong with a bot's commands, in words for whoever writes the bot.
pub fn check_commands(commands: &[BotCommand]) -> Result<(), String> {
    fn text(what: &str, text: &str) -> Result<(), String> {
        if text.chars().count() > DESCRIPTION_CHARS || text.chars().any(misleads) {
            return Err(format!(
                "{what}: at most {DESCRIPTION_CHARS} characters, on one line"
            ));
        }
        Ok(())
    }
    fn unique<'a>(names: impl Iterator<Item = &'a str>, what: &str) -> Result<(), String> {
        let mut seen = std::collections::BTreeSet::new();
        for name in names {
            if !valid_name(name) {
                return Err(format!(
                    "{what} \"{}\": a name has a to z, digits, - and _, at most {COMMAND_NAME_CHARS}",
                    name.chars().take(40).collect::<String>()
                ));
            }
            if !seen.insert(name) {
                return Err(format!("{what} \"{name}\" is there twice"));
            }
        }
        Ok(())
    }
    if commands.len() > MAX_COMMANDS {
        return Err(format!("a bot has at most {MAX_COMMANDS} commands"));
    }
    unique(commands.iter().map(|c| c.name.as_str()), "command")?;
    for command in commands {
        let of = format!("/{}", command.name);
        text(&format!("{of}, description"), &command.description)?;
        if command.options.len() > MAX_OPTIONS {
            return Err(format!("{of} has more than {MAX_OPTIONS} options"));
        }
        let names = command.options.iter().map(|o| o.name.as_str());
        unique(names, &format!("{of}, option"))?;
        let mut optional = false;
        for option in &command.options {
            let of = format!("{of}, {}", option.name);
            text(&format!("{of}, description"), &option.description)?;
            // Options are typed in order, so nothing needed can follow what may be left out.
            if option.required && optional {
                return Err(format!("{of}: required options come first"));
            }
            optional |= !option.required;
            if (option.kind == OptionKind::Choice) == option.choices.is_empty() {
                return Err(format!("{of}: choices belong to the kind \"choice\""));
            }
            if option.choices.len() > MAX_CHOICES {
                return Err(format!("{of} has more than {MAX_CHOICES} choices"));
            }
            for choice in &option.choices {
                if choice.trim().is_empty() {
                    return Err(format!("{of}: a choice is empty"));
                }
                text(&format!("{of}, choice"), choice)?;
            }
        }
    }
    Ok(())
}

// ---- its owner -------------------------------------------------------------------------------

/// `POST /users/@me/bots`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateBotRequest {
    pub name: String,
}

/// One of my bots: `GET /users/@me/bots`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnBot {
    pub user: User,
    /// Others may add it to their servers.
    pub public: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    pub created_at: i64,
    /// Whether it has a key to sign in with.
    pub has_key: bool,
    pub online: bool,
    /// How many servers it is in.
    pub spaces: u32,
}

/// `PATCH /users/@me/bots/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateBotRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    #[serde(flatten)]
    pub profile: UpdateMeRequest,
}

/// `PUT /users/@me/bots/{id}/key`: the bot's keys, made by its owner's app and vouched for by
/// it. Whatever ran with the ones before is signed out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetBotKeyRequest {
    pub device: RegisterDeviceRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotToken {
    /// Only shown now: the server keeps its hash.
    pub token: String,
}

// ---- in a server -----------------------------------------------------------------------------

/// `GET /bots/{id or name}`: what someone sees before adding it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotProfile {
    pub user: User,
    pub owner: User,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, deserialize_with = "crate::compat::lenient_vec")]
    pub commands: Vec<BotCommand>,
    /// Whether whoever asks may add it to a server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub addable: bool,
}

/// `GET /spaces/{id}/bots`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceBot {
    #[serde(flatten)]
    pub bot: BotProfile,
    /// Whose rights it is held to.
    pub added_by: Id,
    /// What it was allowed.
    pub permissions: Permissions,
    /// What is left of that: whoever added it may have lost some.
    pub effective: Permissions,
    #[serde(default)]
    pub hears: Hears,
    /// The channels it reads, of those whoever asks can see.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<Id>,
    /// Those of `reads` whose current key it was not given: it reads nothing new there until it
    /// is let in again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lacks_key: Vec<Id>,
}

/// What a bot is told of a server, beyond what people send it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hears {
    /// Who joins and leaves.
    #[serde(default)]
    pub joins: bool,
    /// Who is timed out, removed or banned, and by whom. Only while whoever added the bot can see
    /// the audit log.
    #[serde(default)]
    pub moderation: bool,
}

/// `PUT /spaces/{id}/bots/{bot}`: adds it, or changes what it may do. Whoever does that is the
/// one it is held to from then on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutSpaceBotRequest {
    pub permissions: Permissions,
    #[serde(default)]
    pub hears: Hears,
}

/// `POST /channels/{id}/bots/{bot}/calls`: a command for a bot, sealed to its key
/// ([`CallBody`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCallRequest {
    /// Made up by the client; the bot's answers name it.
    pub call: String,
    pub sealed: Envelope,
}

// ---- the bot ---------------------------------------------------------------------------------

/// `GET /bot`: all a bot knows of where it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSelf {
    pub user: User,
    pub owner: Id,
    #[serde(default, deserialize_with = "crate::compat::lenient_vec")]
    pub spaces: Vec<BotSpace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSpace {
    pub id: Id,
    pub name: String,
    pub permissions: Permissions,
    /// Those it may post in, or reads.
    #[serde(default, deserialize_with = "crate::compat::lenient_vec")]
    pub channels: Vec<BotChannel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotChannel {
    pub id: Id,
    pub name: String,
    pub kind: ChannelKind,
    /// Of its current key; none until a member's app has made one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letterbox: Option<SignedLetterbox>,
    /// Whether it gets what is written there ([`BotReadEvent`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reads: bool,
}

/// `GET /bot/channels/{id}/keys?device=`: the keys of a channel the bot reads, sealed for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotChannelKeys {
    pub keys: Vec<SealedChannelKey>,
    /// What the makers of those keys said they are.
    #[serde(default)]
    pub checks: Vec<EpochCheck>,
}

/// `PUT /bot/commands`: all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetCommandsRequest {
    pub commands: Vec<BotCommand>,
}

/// `POST /bot/channels/{id}/messages`, also in a direct message with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSendRequest {
    pub nonce: String,
    pub e2ee: Envelope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentions: Option<Mentions>,
}

/// `PATCH /bot/channels/{id}/messages/{mid}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotEditRequest {
    pub e2ee: Envelope,
}

/// `POST /bot/calls/{call}/replies`: something only whoever called gets ([`ReplyBody`]). It is
/// passed on, not stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotReplyRequest {
    pub user_id: Id,
    pub sealed: Envelope,
}

// ---- on the gateway --------------------------------------------------------------------------

/// To the bot: someone used it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCallEvent {
    pub call: String,
    pub channel_id: Id,
    /// None in a direct message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<Id>,
    pub user: User,
    /// What they may do in that channel, so that a bot does nothing for somebody that they could
    /// not do themselves.
    #[serde(default = "Permissions::empty")]
    pub permissions: Permissions,
    pub sealed: Envelope,
}

/// To the bot: something happened in a server, of what it was allowed to hear ([`Hears`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotEvent {
    pub space_id: Id,
    pub user: User,
    #[serde(flatten)]
    pub what: Happened,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum Happened {
    Joined,
    /// By themselves or not.
    Left,
    Kicked {
        by: User,
    },
    Banned {
        by: User,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Unbanned {
        by: User,
    },
    /// 0 seconds: a timeout was taken back.
    TimedOut {
        by: User,
        seconds: u32,
    },
    #[serde(other)]
    Unknown,
}

/// To the bot: something in a channel it reads, or in a thread there. Nothing of what bots or
/// webhooks write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotReadEvent {
    pub space_id: Id,
    /// The channel whose keys open it: for a thread, the one it is in.
    pub keys_of: Id,
    #[serde(flatten)]
    pub what: BotRead,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum BotRead {
    Written {
        message: Box<Message>,
        /// What its author may do there.
        #[serde(default = "Permissions::empty")]
        permissions: Permissions,
    },
    Edited {
        message: Box<Message>,
        #[serde(default = "Permissions::empty")]
        permissions: Permissions,
    },
    Deleted {
        channel_id: Id,
        messages: Vec<Id>,
    },
    #[serde(other)]
    Unknown,
}

/// To the person: an answer only for them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotReplyEvent {
    pub call: String,
    pub channel_id: Id,
    pub bot_id: Id,
    pub sealed: Envelope,
}

// ---- sealed ----------------------------------------------------------------------------------

/// What is in a call. Only the bot opens it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallBody {
    /// The same as outside, so that the server cannot pass off one call as another.
    pub call: String,
    /// Unix ms, so that the server cannot repeat an old one later.
    pub at: i64,
    #[serde(flatten)]
    pub what: Call,
    /// Where to put an answer for the whole channel: from the asker, so the server cannot give
    /// the bot another one. None in a direct message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letterbox: Option<Letterbox>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum Call {
    Command {
        name: String,
        /// By name; texts, numbers, and yes or no.
        #[serde(default)]
        options: BTreeMap<String, serde_json::Value>,
    },
    /// A button, or a choice from a list, under a message of the bot.
    Press {
        message: Id,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<String>,
    },
    /// Somebody wrote a message that names the bot. Only that message comes to it.
    Mention { message: Id, text: String },
    /// Only the letterbox: the channel's key changed before the bot had answered.
    Letterbox,
    /// From a newer app.
    #[serde(other)]
    Unknown,
}

/// What is in an answer only for whoever called.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyBody {
    pub call: String,
    pub at: i64,
    #[serde(flatten)]
    pub what: Reply,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum Reply {
    Text {
        text: String,
    },
    /// It has done what it was asked and has nothing to say.
    Done,
    /// It needs the letterbox of the channel's new key.
    NeedsLetterbox,
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, options: Vec<CommandOption>) -> BotCommand {
        BotCommand {
            name: name.into(),
            description: "Does it".into(),
            options,
        }
    }

    fn option(name: &str, kind: OptionKind, required: bool, choices: &[&str]) -> CommandOption {
        CommandOption {
            name: name.into(),
            kind,
            required,
            choices: choices.iter().map(|c| (*c).to_owned()).collect(),
            ..CommandOption::default()
        }
    }

    #[test]
    fn controls_are_checked_in_words() {
        let button = |id: &str, label: &str| Control::Button {
            id: id.into(),
            label: label.into(),
            style: ButtonStyle::Normal,
        };
        let link = |url: &str| Control::Link {
            label: "Look".into(),
            url: url.into(),
        };
        let list = |choices: &[&str]| Control::Choice {
            id: "list".into(),
            label: "Which".into(),
            choices: choices.iter().map(|c| (*c).to_owned()).collect(),
        };
        let fine = [
            button("a", "Yes"),
            link("https://example.org/x?y=1"),
            list(&["one", "two"]),
            Control::Unknown,
        ];
        assert_eq!(check_controls(&fine), Ok(()));
        for wrong in [
            vec![button("a", "Yes"), button("a", "No")],
            vec![button("", "Yes")],
            vec![button("a", " ")],
            vec![button("a", "two\nlines")],
            vec![button("a", &"x".repeat(81))],
            vec![button("a", "gro.elpmaxe\u{202e}")],
            vec![link("file:///etc/passwd")],
            vec![link("javascript:alert(1)")],
            vec![link("https://example.org/ evil")],
            vec![list(&[])],
            vec![Control::Unknown; 26],
        ] {
            assert!(check_controls(&wrong).is_err(), "{wrong:?}");
        }
        // Newer kinds do not take the message with them.
        let newer: Vec<Control> = serde_json::from_str(
            r#"[{"kind":"slider","id":"x"},{"kind":"button","id":"a","label":"A","style":"loud"}]"#,
        )
        .unwrap();
        assert_eq!(newer, [Control::Unknown, button("a", "A")]);
    }

    #[test]
    fn commands_are_checked_in_words() {
        let ok = command(
            "roll",
            vec![
                option("die", OptionKind::Choice, true, &["d6", "d20"]),
                option("times", OptionKind::Number, false, &[]),
            ],
        );
        assert_eq!(check_commands(std::slice::from_ref(&ok)), Ok(()));
        let wrong = |commands: &[BotCommand]| check_commands(commands).unwrap_err();
        assert!(wrong(&[ok.clone(), ok.clone()]).contains("twice"));
        for name in ["", "Roll", "a b", "\u{202e}x", &"a".repeat(33)] {
            wrong(&[command(name, Vec::new())]);
        }
        let late = vec![
            option("a", OptionKind::Text, false, &[]),
            option("b", OptionKind::Text, true, &[]),
        ];
        assert!(wrong(&[command("x", late)]).contains("come first"));
        wrong(&[command(
            "x",
            vec![option("a", OptionKind::Choice, true, &[])],
        )]);
        wrong(&[command(
            "x",
            vec![option("a", OptionKind::Text, true, &["b"])],
        )]);
        wrong(&vec![ok; MAX_COMMANDS + 1]);
        let mut long = command("x", Vec::new());
        long.description = "é".repeat(DESCRIPTION_CHARS + 1);
        wrong(&[long]);
    }

    #[test]
    fn what_a_newer_side_says_is_unknown_not_an_error() {
        let body: CallBody =
            serde_json::from_str(r#"{"call":"c","at":1,"what":"dance","steps":3}"#).unwrap();
        assert_eq!(body.what, Call::Unknown);
        let option: CommandOption =
            serde_json::from_str(r#"{"name":"who","kind":"member"}"#).unwrap();
        assert_eq!(option.kind, OptionKind::Text);
        let body = CallBody {
            call: "c".into(),
            at: 5,
            what: Call::Command {
                name: "roll".into(),
                options: BTreeMap::from([("sides".into(), 20.into())]),
            },
            letterbox: None,
        };
        let json = serde_json::to_string(&body).unwrap();
        assert_eq!(serde_json::from_str::<CallBody>(&json).unwrap(), body);
    }
}
