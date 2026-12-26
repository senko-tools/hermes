//! What a person's right-click menu does beyond the plain actions: their profile card, how I hear
//! them in voice, and the voice moderation (server mute and deafen, moving and disconnecting).
//! Parts: `profile` (the card), `editing` (changing my own card), `member_actions`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{RopeExt as _, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnimationExt as _, AnyElement, App, Bounds, Context, Entity, FontWeight, Pixels, Point,
    SharedString, Subscription, Window, div,
};
use hermes_client_core::InstanceId;
use hermes_client_core::proto::api::{UpdateMeRequest, VoiceStatePatchRequest};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::{ChannelKind, PresenceStatus, Status};
use hermes_client_core::view;

use crate::menu::{Line, run_line};
use crate::menu_entries::{Action, Target};
use crate::shell::Shell;
use crate::theme::{self, px};

mod editing;
mod member_actions;
mod profile;
use editing::*;
pub(crate) use member_actions::*;

/// An open profile card: whose, in which server (`None` in DMs), and where.
pub struct ProfileCard {
    pub inst: InstanceId,
    pub space: Option<Id>,
    pub user: Id,
    pub at: crate::modal::PopupFrom,
    /// When they were last online, once the server has said.
    pub last_online: Option<i64>,
    /// Their "About me", once the profile is fetched.
    pub bio: Option<String>,
    /// The text of my profile being edited where it shows, if any.
    pub field: Option<FieldEdit>,
    /// Where my banner, picture and presence dot are on screen, for their menus to open beside.
    parts: Rc<RefCell<HashMap<ProfilePart, Bounds<Pixels>>>>,
}

/// How long a fetched profile is shown again without asking the server.
const PROFILE_FRESH: std::time::Duration = std::time::Duration::from_secs(10);

/// A profile fetched for the card (see [`Shell::profile_cache`]).
pub enum FetchedProfile {
    /// Asked for; not here yet.
    Loading,
    Ready {
        at: std::time::Instant,
        last_online: Option<i64>,
        bio: Option<String>,
    },
}

/// What on my own card opens a menu: the banner, the picture, the presence dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProfilePart {
    Banner,
    Avatar,
    Presence,
}

/// What text of my profile can be edited on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileField {
    Name,
    Status,
    Bio,
}

impl ProfileField {
    /// What it is, in a sentence.
    fn words(self) -> &'static str {
        match self {
            ProfileField::Name => "name",
            ProfileField::Status => "status",
            ProfileField::Bio => "text about you",
        }
    }

    /// The longest it may be, in characters (the server's limits).
    fn max_chars(self) -> usize {
        match self {
            ProfileField::Name => 32,
            ProfileField::Status => 128,
            ProfileField::Bio => 190,
        }
    }
}

/// A text of my profile being edited on the card, in an input that takes its place.
pub struct FieldEdit {
    pub field: ProfileField,
    input: FieldInput,
    _events: Subscription,
}

/// One line (the name, the status), or lines that wrap and grow (the "About me").
#[derive(Clone)]
enum FieldInput {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

impl FieldInput {
    fn value(&self, cx: &App) -> String {
        match self {
            FieldInput::Line(input) => input.read(cx).value().to_string(),
            FieldInput::Area(input) => input.read(cx).value().to_string(),
        }
    }
}

/// The width of a profile card.
const CARD_WIDTH: f32 = 300.;
/// The size of the picture on it.
const CARD_AVATAR: f32 = 80.;

/// How tall a line of text is, for its font size (gpui's default line height).
const LINE: f32 = std::f32::consts::GOLDEN_RATIO;
/// The space a textarea of the smallest size keeps at its sides.
const AREA_INSET: f32 = 4.;
const BLACK: gpui_kit::Rgba = gpui_kit::Rgba {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const WHITE: gpui_kit::Rgba = gpui_kit::Rgba {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
/// What a picture of my card darkens by under the pointer.
const HOVER_SHADE: gpui_kit::Rgba = gpui_kit::Rgba {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 0.12,
};
