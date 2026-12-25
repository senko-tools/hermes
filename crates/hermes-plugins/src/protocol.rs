//! What Hermes and a plugin's process say to each other: one JSON object a line, over the
//! process's input and output. A plugin of the unsafe kind speaks the same.

use std::collections::{BTreeMap, BTreeSet};

use crate::manifest::Permission;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The longest line; a longer one ends the plugin.
pub const MAX_LINE: usize = 1024 * 1024;

/// From Hermes to the plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToPlugin {
    /// The first message.
    Start {
        id: String,
        version: String,
        main: String,
        /// The plugin's Luau files.
        files: BTreeMap<String, String>,
        /// So that a plugin hears at once what it forgot to ask for. Hermes checks again.
        allowed: BTreeSet<Permission>,
        settings: Value,
        storage: Value,
        /// The script of a bot (`hermes-bot`), which gets `bot` instead of `hermes`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bot: bool,
    },
    /// Something for the plugin to do; answered with [`FromPlugin::Done`]. `ms` is how long it
    /// may work at a time.
    Call {
        id: u64,
        what: String,
        data: Value,
        ms: u64,
    },
    /// Answered with [`FromPlugin::Pong`]: it still listens.
    Ping,
    /// The answer to something it asked for with a `request` number.
    Reply {
        request: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default)]
        data: Value,
    },
}

/// From the plugin to Hermes, which checks each against what was allowed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FromPlugin {
    /// Its main file ran.
    Ready,
    Pong,
    /// A call is done.
    Done {
        id: u64,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        data: Value,
    },
    /// Something in it went wrong outside of a call.
    Failed {
        error: String,
    },
    Log {
        text: String,
    },
    Notify {
        text: String,
    },
    /// All of its storage, after a change.
    Store {
        data: Value,
    },
    Command {
        name: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        shortcut: String,
    },
    /// It wants to see messages before they are sent.
    OnSend,
    MenuEntry {
        id: String,
        label: String,
    },
    /// It wants to hear of new messages.
    OnMessage,
    Panel {
        id: String,
        title: String,
        #[serde(default)]
        content: Option<Node>,
    },
    Clipboard {
        text: String,
    },
    Open {
        url: String,
    },
    Send {
        request: u64,
        chat: String,
        text: String,
    },
    Fetch {
        request: u64,
        url: String,
        #[serde(default)]
        method: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default)]
        body: String,
    },
    /// Only from bots (docs/bots.md): `what` it wants done with `data`; answered if it has a
    /// `request` number.
    Bot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<u64>,
        what: String,
        #[serde(default)]
        data: Value,
    },
}

impl FromPlugin {
    /// What it has to be allowed for this.
    pub fn needs(&self) -> Option<Permission> {
        Some(match self {
            FromPlugin::Ready
            | FromPlugin::Pong
            | FromPlugin::Done { .. }
            | FromPlugin::Failed { .. }
            | FromPlugin::Log { .. }
            | FromPlugin::Bot { .. } => return None,
            FromPlugin::Notify { .. } => Permission::Notify,
            FromPlugin::Store { .. } => Permission::Storage,
            FromPlugin::Command { .. } => Permission::Commands,
            FromPlugin::OnSend => Permission::ComposerTransform,
            FromPlugin::MenuEntry { .. } => Permission::UiMenu,
            FromPlugin::OnMessage => Permission::MessagesRead,
            FromPlugin::Panel { .. } => Permission::UiPanel,
            FromPlugin::Clipboard { .. } => Permission::ClipboardWrite,
            FromPlugin::Open { .. } => Permission::LinksOpen,
            FromPlugin::Send { .. } => Permission::MessagesSend,
            FromPlugin::Fetch { .. } => Permission::Network,
        })
    }
}

/// What a panel shows; Hermes draws it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Text {
        text: String,
        #[serde(default)]
        style: TextStyle,
    },
    Button {
        id: String,
        label: String,
        #[serde(default)]
        primary: bool,
    },
    Switch {
        id: String,
        label: String,
        #[serde(default)]
        on: bool,
    },
    /// One line to type in; its value comes with Enter.
    Input {
        id: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: String,
    },
    /// 0 to 1.
    Progress {
        value: f32,
    },
    Divider,
    Row {
        #[serde(default)]
        children: Vec<Node>,
    },
    Column {
        #[serde(default)]
        children: Vec<Node>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextStyle {
    #[default]
    Normal,
    Title,
    Muted,
    Code,
}

impl Node {
    /// Whether it is small enough to draw: at most 500 parts, 12 deep.
    pub fn fits(&self) -> bool {
        fn count(node: &Node, depth: usize, left: &mut usize) -> bool {
            if depth > 12 || *left == 0 {
                return false;
            }
            *left -= 1;
            match node {
                Node::Row { children } | Node::Column { children } => {
                    children.iter().all(|c| count(c, depth + 1, left))
                }
                _ => true,
            }
        }
        count(self, 1, &mut 500)
    }
}
