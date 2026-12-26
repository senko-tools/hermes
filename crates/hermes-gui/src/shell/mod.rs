//! The root view: the icon rail, the sidebar next to it and the main panel under its header. It
//! owns the state; each feature's module adds its methods.
//!
//! Here: the state and the small helpers; `boot` makes it, `events` feeds it, `render` draws
//! it, with `header`, `navigation`, `layout`, `status` and `updates` for their parts.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::AnimationExt as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyWindowHandle, Context, MouseButton, Pixels, Point, Size, Subscription, Window,
    div,
};
use hermes_client_core::config::ClientConfig;
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::{ChannelKind, PresenceStatus, Status as UserStatus};
use hermes_client_core::store::Changed;
use hermes_client_core::{Core, CoreEvent, CoreEvents, InstanceId};
use tokio::runtime::Handle;

use crate::notice::{Notice, Severity};

use crate::assets::{self, icon};
use crate::channel::{ChatView, Viewer};
use crate::collapsed::Collapsed;
use crate::command_bar::CommandBar;
use crate::desktop::tray::Tray;
use crate::form::Form;
use crate::images::Images;
use crate::keybinds::Keybinds;
use crate::menu::OpenMenu;
use crate::menu_entries::{Action, Target};
use crate::new_dm::NewDm;
use crate::ptt::GlobalKeys;
use crate::results::{Key, ResultsPages};
use crate::screen::{Latest, Share, capture::Capture};
use crate::settings::SettingsPage;
use crate::single_instance::{self, Endpoint};
use crate::space_settings::SpacePage;
use crate::theme::px;
use crate::voice::{Call, NetHistory, VolumeMenu};
use crate::{theme, watchdog};

mod boot;
mod events;
mod header;
mod layout;
mod navigation;
mod render;
mod status;
pub mod surface;
mod updates;
pub use updates::*;

/// What `main` hands to the shell.
pub struct Boot {
    pub core: Core,
    pub events: CoreEvents,
    pub runtime: Handle,
    pub endpoint: Endpoint,
    pub link: Option<String>,
    pub warning: Option<String>,
    pub tray: Option<Tray>,
    pub launched: std::time::Instant,
    pub link_ready: tokio::sync::oneshot::Receiver<()>,
    pub start_hidden: bool,
}

/// A channel of an instance.
pub type ChannelKey = (InstanceId, Id);

/// What the main panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Friends,
    Chat(InstanceId, Id),
    Voice(InstanceId, Id),
    /// Search, mentions or pinned messages.
    Results(Key),
}

/// What sits under a page, outside its fade (`Shell::render_chat_footer`): the same kind going
/// from one page to the next stays put.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FooterKind {
    Composer,
    /// Why there is no message box (no permission, or a preview).
    Notice,
    /// The bar of selected messages.
    Selection,
}

/// The rail's selected icon, which decides what the sidebar lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selected {
    /// The app icon: Friends, with the DMs in the sidebar.
    Home,
    /// A space: its channels.
    Space(InstanceId, Id),
}

/// A notice shown over the content area until dismissed; info and success notices go away by
/// themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub text: String,
    pub level: Level,
    /// Which status this is: a timer only clears the one it was started for.
    pub serial: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Warning,
    Error,
}

/// How long an info line stays: `general.status_seconds`.
static INFO_SECONDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(5);

/// Counts the frames drawn while frames keep coming, and says in the log how many per second
/// that was, focused or not (#66). A pause starts a new count, so idle time doesn't lower it.
#[derive(Default)]
struct FrameRate {
    since: Option<Instant>,
    last: Option<Instant>,
    frames: u32,
    /// Every frame drawn so far, for the idle test (#103).
    #[cfg(test)]
    total: u64,
}

impl FrameRate {
    /// A pause longer than this between frames starts a new count.
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(250);
    /// How long a count runs before it is logged.
    const SPAN: std::time::Duration = std::time::Duration::from_secs(1);

    fn count(&mut self, focused: bool) {
        #[cfg(test)]
        {
            self.total += 1;
        }
        let now = Instant::now();
        if self
            .last
            .is_none_or(|last| now.duration_since(last) > Self::PAUSE)
        {
            self.since = Some(now);
            self.frames = 0;
        }
        self.last = Some(now);
        self.frames += 1;
        let since = *self.since.get_or_insert(now);
        let span = now.duration_since(since);
        if span >= Self::SPAN {
            let fps = f64::from(self.frames - 1) / span.as_secs_f64();
            tracing::debug!(fps = format!("{fps:.1}"), focused, "frames drawn");
            self.since = Some(now);
            self.frames = 1;
        }
    }
}

/// The member list of each (instance, channel) shown.
type MemberGroupsCache =
    std::cell::RefCell<HashMap<(InstanceId, Id), std::rc::Rc<Vec<crate::members::MemberEntry>>>>;

pub struct Shell {
    pub core: Core,
    pub runtime: Handle,
    pub window: AnyWindowHandle,
    /// What the views show. Equal to `core.config()` except while a slider is being dragged.
    pub config: ClientConfig,
    pub page: Page,
    pub selected: Selected,
    /// The channels last open in each space, the latest last: the latest is reopened when the
    /// space is selected again, and the one before when it is deleted.
    pub recent_channels: HashMap<(InstanceId, Id), Vec<Id>>,
    pub collapsed: Collapsed,
    /// How many times each category was opened by a click: its rows fade in under a new key.
    pub category_opened: HashMap<(InstanceId, Id), u32>,
    pub chats: HashMap<ChannelKey, ChatView>,
    pub images: Images,
    pub status: Option<Status>,
    status_serial: u64,
    /// How far down the notices over the content area reach (`notice::stack`).
    notice_height: std::rc::Rc<std::cell::Cell<f32>>,
    /// Where the right button went down, until it comes up.
    pub right_pressed: Option<Target>,
    /// The page drawn in the last frame, and the one fading out after a change (with a serial
    /// for its animation).
    shown_page: Option<Page>,
    leaving: Option<(Page, u64)>,
    page_serial: u64,
    /// The footer kind drawn in the last frame, the page serial it was last compared at, and a
    /// serial for its fade, which only plays when a page change also changed the kind.
    footer_kind: Option<FooterKind>,
    footer_seen: u64,
    footer_serial: u64,
    /// The footer of the leaving page, when its kind differs from the new one's: it fades out
    /// with the page (its page serial).
    footer_leaving: Option<(Page, u64)>,
    /// The message whose file the mouse is over: its highlight stays off.
    pub hovered_file: Option<hermes_client_core::proto::id::Id>,
    /// What the pointer is over, of the things that change on a spring under it (`hover.rs`).
    pub hovered: HashSet<gpui_kit::SharedString>,
    /// The keys `track_hover` was given while drawing the last frame. Something that is no
    /// longer drawn never hears the pointer leave, so its key is dropped from `hovered` instead.
    pub hover_tracked: surface::PerWindow<HashSet<gpui_kit::SharedString>>,
    /// The window being drawn now (`track_hover` notes hovers for it).
    pub rendering: std::rc::Rc<std::cell::Cell<Option<gpui_kit::WindowId>>>,
    /// The window that owns menus, dialogs and the selection (`surface.rs`).
    pub surface: std::rc::Rc<std::cell::Cell<gpui_kit::WindowId>>,
    /// What small things (badges, chips) showed last, kept a moment after they go so they can
    /// play out (`Shell::outgoing`).
    pub outgoing: crate::hover::Outgoing,
    /// Where each option of a segmented choice sat last frame, by control id (`ui::segmented`).
    pub segment_spans: crate::ui::Spans,
    /// Keyboard focus of our own controls, by control id.
    pub control_focus: std::cell::RefCell<HashMap<gpui_kit::SharedString, gpui_kit::FocusHandle>>,
    /// What holds the keyboard focus this frame, for text boxes' focus rings.
    pub focus_holder: Option<gpui_kit::FocusHandle>,
    /// The control that shows its focus ring this frame: focused, from the keyboard.
    pub focus_shown: Option<gpui_kit::SharedString>,
    /// The copy button used a moment ago: it says "Copied".
    pub copied: Option<String>,
    /// Code blocks' own scrolling and "Show all" (#65).
    pub code_blocks: crate::channel::CodeBlocks,
    /// What is playing its way out, with the serial of its close (`modal.rs`).
    pub closing_serials: HashMap<&'static str, u64>,
    pub closing_serial: u64,
    /// Messages and reaction chips drawn before (`channel.rs`).
    pub reactions_seen: std::cell::RefCell<crate::channel::ReactionsSeen>,
    /// A stand-in for an unreadable message was drawn since the last tick: its characters change.
    pub scramble_drawn: std::cell::Cell<bool>,
    /// A slow mode countdown is on screen.
    pub slow_mode_drawn: std::cell::Cell<bool>,
    /// While `buffer.animate_stand_ins` is off: the moment the stand-ins are drawn as, taken when
    /// they are first drawn after the channel opened or the setting went off (#99).
    pub stand_in_frozen_at: std::cell::Cell<Option<u64>>,
    /// Instances whose connection banner showed: `None` while it does, then when the
    /// connection came back (the banner says so for a moment).
    pub reconnect_banner: std::cell::RefCell<HashMap<InstanceId, Option<Instant>>>,
    /// What each row of the channel list on screen (sidebar or space settings) is, as last
    /// drawn: a channel or a category, and whether it is inside a category.
    pub sidebar_order: std::rc::Rc<std::cell::RefCell<HashMap<Id, (crate::drag::Shape, bool)>>>,
    /// Where those rows were, in window pixels, as dragging last saw them (top, bottom).
    pub drag_rows: std::rc::Rc<std::cell::RefCell<HashMap<Id, (f32, f32)>>>,
    /// Where a dragged channel would land.
    pub drop_at: std::rc::Rc<std::cell::Cell<Option<crate::drag::Slot>>>,
    /// The voice panel's height as last painted, in window pixels.
    pub voice_panel_height: std::rc::Rc<std::cell::Cell<f32>>,
    /// Chat text selected with the mouse.
    pub selection: crate::selection::TextSelection,
    pub menu: Option<OpenMenu>,
    /// The popup the mouse press going on closed (`Shell::note_dismissed`). Cleared when
    /// each press starts.
    pub dismissed_by_press: Option<crate::modal::PopupKey>,
    /// Where the last menu opened: what its entries open goes there too.
    pub menu_at: Point<Pixels>,
    /// The same, with what was clicked: popups its entries open hug it.
    pub menu_from: crate::modal::PopupFrom,
    /// What popups can hug, as last painted: every element with a menu, and the buttons that
    /// open popups. Filled while painting, emptied at the start of each frame.
    pub popup_triggers: surface::PerWindow<Vec<gpui_kit::Bounds<Pixels>>>,
    /// Bordered bars (the user panel, the voice panel, the page header): a menu over or under
    /// something inside one clears the whole bar, border included (#14).
    pub popup_bars: surface::PerWindow<Vec<gpui_kit::Bounds<Pixels>>>,
    /// The pointer is over a letter of selectable text: the root shows the text cursor.
    pub pointer_over_text: bool,
    /// The profile card that is open.
    pub profile: Option<crate::user_menu::ProfileCard>,
    /// Profiles fetched for the card lately, so opening it again soon does not ask again.
    pub profile_cache: HashMap<(InstanceId, Id), crate::user_menu::FetchedProfile>,
    /// A destructive menu action waiting for confirmation.
    pub confirm: Option<(Target, Action)>,
    /// Signed-in devices to sign out, waiting for "Sign out" in the dialog (Settings › Account).
    pub confirm_revoke: Option<Vec<Id>>,
    /// A dialog about my keys (`recovery.rs`).
    pub recovery: Option<crate::recovery::RecoveryDialog>,
    /// Other devices' requests for my keys I set aside.
    pub links_set_aside: HashSet<Id>,
    pub add_instance: Option<crate::setup::AddInstance>,
    pub form: Option<Form>,
    /// The settings page, over the whole window.
    pub settings: Option<SettingsPage>,
    /// The tab the settings page opens on.
    pub settings_tab: crate::settings::Tab,
    /// The UI scale slider's value while it is dragged: applied on release, because the slider
    /// would change size under the pointer otherwise.
    pub ui_scale_draft: Option<f64>,
    /// Names of the themes, and each loaded for the previews in settings (or what is wrong with
    /// its file).
    pub themes: Vec<String>,
    pub theme_previews: Vec<(String, Result<crate::theme::Theme, String>)>,
    /// What each opened space's settings remember, and the one showing.
    pub space_pages: HashMap<(InstanceId, Id), SpacePage>,
    pub open_space_page: Option<(InstanceId, Id)>,
    pub results: ResultsPages,
    /// What a results page goes back to.
    pub previous_page: Option<Page>,
    pub command_bar: Option<CommandBar>,
    pub emoji_picker: Option<crate::emoji_picker::EmojiPicker>,
    pub keybinds: Keybinds,
    /// What the Friends page lists.
    pub friends_tab: crate::friends::FriendsTab,
    /// The member list shows next to a chat.
    pub show_members: bool,
    pub sidebar_visible: bool,
    /// The sidebar's edge is being dragged: where the drag started, and the width then.
    pub resizing: Option<(f32, f32)>,
    /// What is being resized is the member list, not the sidebar.
    pub resizing_members: bool,
    pub resizing_thread: bool,
    /// The thread beside its channel's chat.
    pub thread: Option<crate::channel::thread::OpenThread>,
    /// A thread just closed, whose draft is still to be kept.
    pub closed_thread: Option<ChannelKey>,
    /// The thread's message box had the keyboard last, not the channel's.
    pub thread_has_box: bool,
    /// Set while the thread's pane is built (`hover::track_hover`).
    pub hover_scope: std::cell::Cell<&'static str>,
    /// The status went idle by itself, so it comes back by itself.
    pub auto_idle: bool,
    /// When my microphone was last heard in voice, or this call started.
    pub last_spoke: std::time::Instant,
    /// When a message sound last played: a burst of messages plays one.
    pub last_message_sound: Option<std::time::Instant>,
    /// What the system asked for, under the setting.
    pub system_reduce_motion: bool,
    /// A newer release, if the update check found one.
    pub update: Option<hermes_client_core::update::Update>,
    /// The notice about it was closed: later checks don't bring it back.
    pub update_dismissed: bool,
    /// The "what's new" popup of [`Shell::update`] is open.
    pub update_notes_open: bool,
    /// Where "Check for updates" on the About page is.
    pub update_check: UpdateCheck,
    /// The time and date codes popup is open (`time_codes`).
    pub time_codes_open: bool,
    /// Counts the forms sent off.
    pub form_serial: u64,
    /// The server whose "Server info" popup is open (`space_info`).
    pub space_info: Option<(InstanceId, Id)>,
    /// The updater's window, while it is open.
    pub updater: Option<crate::updater_window::Updater>,
    /// "Not now" on the newer-server banner, for this run.
    pub newer_server_dismissed: bool,
    /// A crash report from last time, offered until dismissed (`crash_notice`).
    pub crash_report: Option<std::path::PathBuf>,
    pub new_dm: Option<NewDm>,
    /// The system is in dark mode.
    pub system_dark: bool,
    /// Picking where a message is forwarded to.
    pub forward: Option<crate::forward::Forward>,
    /// Files on their way to the disk, or just arrived.
    pub downloads: Vec<crate::downloads::Download>,
    /// Who reacted, for the messages whose reactions were pointed at.
    pub reactors: HashMap<(InstanceId, Id), crate::channel::Reactors>,
    /// The full-size image viewer.
    pub viewer: Option<Viewer>,
    /// The safety number of a conversation.
    pub keys_dialog: Option<crate::encryption::KeysDialog>,
    /// The popup over an unencrypted chat that was just opened.
    pub unencrypted_popup: Option<(InstanceId, Id)>,
    /// "Sign out?" for this account, beside what offered it (`sign_out.rs`).
    pub sign_out: Option<(InstanceId, crate::modal::PopupFrom)>,
    /// The card of my accounts, beside what opened it (`accounts.rs`, #100).
    pub accounts_card: Option<(crate::accounts::CardFor, crate::modal::PopupFrom)>,
    /// How far the rail's servers are scrolled.
    pub rail_scroll: gpui_kit::ScrollHandle,
    /// The rail slot last selected: the pill springs on from there.
    pub rail_pill_slot: std::cell::Cell<f32>,
    /// Per highlighted sidebar row: the state it changed from and the one it shows, so a change
    /// between two highlighted states crossfades instead of growing the bar again.
    /// How tall each row growing into the chat turned out, by its animation key (see
    /// `channel::grow_in`).
    pub grow_heights: crate::channel::GrowHeights,
    /// Colours of code blocks already worked out.
    pub syntax_cache: std::cell::RefCell<crate::syntax::Cache>,
    pub row_tints: std::cell::RefCell<
        std::collections::HashMap<String, (crate::sidebar::RowState, crate::sidebar::RowState)>,
    >,
    /// Message text parsed already, by what it depends on. Parsing and resolving mentions per
    /// visible row per frame was the biggest cost of drawing a chat.
    pub markup_cache: std::cell::RefCell<HashMap<u64, std::rc::Rc<Vec<crate::markup::Block>>>>,
    /// Link previews by address (`[buffer] link_previews`).
    pub link_cards: HashMap<String, crate::link_card::LinkCard>,
    /// The member list, grouped and sorted, per server.
    pub member_groups_cache: MemberGroupsCache,
    pub member_list: std::cell::RefCell<crate::members::MemberList>,
    /// Plays mouse-wheel notches back smoothly.
    pub smooth_scroll: crate::smooth_scroll::SmoothScroll,
    /// When the window is next drawn for a moving picture (a timer waits for it), if it is.
    redraw_at: std::rc::Rc<std::cell::Cell<Option<std::time::Instant>>>,
    /// Sound and video files that were clicked: loading, playing or paused.
    pub media: crate::media::cards::Media,
    /// A picked picture being cropped before it is uploaded.
    pub crop: Option<crate::crop::Crop>,
    /// Local UTC offset for timestamps, read once at startup.
    pub utc_offset: i64,
    pub next_upload: u64,
    /// The voice message being recorded.
    pub voice_message: Option<crate::channel::VoiceMessage>,
    /// A join in progress: further requests wait for it.
    pub joining: Option<ChannelKey>,
    /// Leaving voice is still running; a join asked for meanwhile waits in
    /// [`Shell::join_after_leave`] instead of being dropped.
    pub leaving_voice: bool,
    pub join_after_leave: Option<ChannelKey>,
    pub headphones_hint_shown: bool,
    /// Microphone level in dBFS while the meter runs.
    pub input_level: f32,
    /// Whether the microphone would go through now, as the input mode decides.
    pub input_open: bool,
    /// The warning marks on the speakers (`[0]`) and microphone buttons that were dismissed;
    /// a new device problem shows them again (#84).
    pub device_marks_hidden: [bool; 2],
    /// The last run of the Diagnostics tab.
    pub diagnostics: Option<crate::diagnostics::Run>,
    /// `input_open` as the meter last drew it.
    pub meter_open: bool,
    /// What the level meter's bar shows, and when it was last drawn.
    pub meter_shown: f32,
    pub meter_drawn: Instant,
    /// The push-to-talk key is held.
    pub ptt_down: bool,
    /// What the push-to-talk thread watches.
    pub ptt_keys: Arc<Mutex<Vec<u16>>>,
    /// Keys held in the focused window, for push-to-talk where it cannot be heard globally.
    pub ptt_held: crate::ptt::Held,
    /// Focused when nothing else is, so the window's key events always pass the root.
    pub root_focus: gpui_kit::FocusHandle,
    /// A ringing incoming call (the banner).
    pub call: Option<Call>,
    pub volume_menu: Option<VolumeMenu>,
    /// The voice connection's last minutes.
    pub net: NetHistory,
    /// How many seconds the network graphs show.
    pub net_range: usize,
    /// Which measure the network popup graphs (its tiles' order).
    pub net_graph: usize,
    /// Where the pointer is along the network graphs, 0 to 1.
    pub net_hover: Option<f32>,
    /// The window's size, as last drawn.
    pub viewport: Size<Pixels>,
    /// The network details are open, where they were asked for.
    pub network_open: Option<crate::modal::PopupFrom>,
    /// The size of the voice room's tile area, as last drawn.
    pub room_area: Size<Pixels>,
    /// My camera, on for the room or only for me (`camera_dialog`).
    pub camera: Option<crate::screen::camera::Camera>,
    pub camera_dialog: Option<crate::camera_dialog::CameraDialog>,
    /// The latest picture of each camera I see, mine included.
    pub cameras: HashMap<ChannelKey, Share>,
    /// Whose cameras I receive now.
    pub watched_cameras: HashSet<ChannelKey>,
    /// A screen reader is listening to the window being drawn.
    pub reader_on: std::cell::Cell<bool>,
    /// The chat whose messages have the keyboard in the window being drawn, or had it before the
    /// menu that is open.
    pub walking: Option<ChannelKey>,
    /// What had the keyboard before the menu, and what is read out about the menu.
    /// The second is the menu's own.
    pub before_menu: Option<(gpui_kit::FocusHandle, gpui_kit::FocusHandle)>,
    pub menu_reading: std::rc::Rc<std::cell::RefCell<crate::menu::MenuReading>>,
    /// Whose cameras I don't want to see (until Hermes closes).
    pub hidden_cameras: HashSet<ChannelKey>,
    /// They show small enough for their low layer.
    pub cameras_small: bool,
    /// The share picker, while it is open.
    pub share_menu: Option<crate::share_picker::SharePicker>,
    /// Counts the picker's openings, so an old refresh loop stops.
    pub share_generation: u64,
    /// The screens that can be shared, primary first.
    pub screen_list: Vec<crate::screen::capture::ScreenInfo>,
    /// My running screen share capture.
    pub capture: Option<Capture>,
    /// The desktop's share dialog (Wayland) is open.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub picking_share: bool,
    /// My share's sound, while it is sent.
    pub share_sound: Option<crate::screen::sound::ShareSound>,
    /// The latest picture of each screen share I watch.
    pub screens: HashMap<ChannelKey, Share>,
    /// The screen share shown alone in the voice room (clicked to enlarge).
    pub enlarged_share: Option<ChannelKey>,
    /// The screen shares I chose to watch (forgotten when the share or my call ends). They are
    /// received only while their voice room shows, so a hidden room costs nothing.
    /// Additions other people make (`plugins`).
    pub plugins: crate::plugins::Plugins,
    pub watching_shares: HashSet<ChannelKey>,
    /// Shares in the voice room show small enough for their low layer.
    pub shares_small: bool,
    pub screen_latest: Option<Arc<Latest>>,
    /// A share shown in a window of its own.
    pub popped_out: crate::screen::popout::PoppedOut,
    /// The voice overlay window (`voice::overlay`).
    pub overlay: surface::ExtraWindow,
    /// Where the open (or opening) overlay was placed; another place opens it again.
    pub overlay_place: Option<crate::voice::OverlayPlace>,
    /// The call in a window of its own (`voice::call_window`), and which call.
    pub call_window: surface::ExtraWindow,
    pub call_window_key: Option<ChannelKey>,
    /// Chats in windows of their own (`channel::popout_chat`).
    pub chat_windows: HashMap<ChannelKey, crate::channel::ChatWindowState>,
    /// The chat windows open at the last quit were opened again.
    pub chat_windows_reopened: bool,
    /// Hermes is quitting: windows closing now stay listed to open again next time.
    pub quitting: bool,
    pub launched: std::time::Instant,
    /// Whether a frame was rendered yet (the startup log).
    first_frame: std::cell::Cell<bool>,
    /// Frames drawn in the current run of frames, for the frame-rate log (#66).
    frame_rate: FrameRate,
    pub first_chat: std::cell::Cell<bool>,
    /// Accounts whose gateway was READY once since the start (each is logged the first time).
    pub gateways_ready: std::collections::HashSet<InstanceId>,
    /// The sidebar showed a server's channels once (logged for the startup time).
    pub first_server: std::cell::Cell<bool>,
    pub tray: Option<Tray>,
    pub global_keys: Option<GlobalKeys>,
    /// The window is shown (not hidden in the tray).
    pub window_visible: bool,
    /// The window's scale factor, as last drawn.
    pub scale: f32,
    /// What was open last time: opens once its instance is ready.
    restore: Option<(InstanceId, Id)>,
    /// The title last given to the window.
    title: String,
    /// The colour last given to the title bar.
    title_bar: Option<gpui_kit::Rgba>,
    /// The unread count shown on the taskbar button.
    taskbar_count: Option<u32>,
    /// Give the keyboard to the open chat's message box at the next draw.
    pub focus_composer: bool,
    /// The window has the keyboard focus.
    pub focused: bool,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    /// How many frames this window has drawn (`render` calls), for the idle test (#103).
    #[cfg(test)]
    pub fn frames_drawn(&self) -> u64 {
        self.frame_rate.total
    }

    // ---- async --------------------------------------------------------------------------------

    /// Runs `work` on the tokio runtime and `then` with its result on the UI thread.
    pub fn run<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        work: impl Future<Output = T> + Send + 'static,
        then: impl FnOnce(&mut Shell, T, &mut Window, &mut Context<Shell>) + 'static,
    ) {
        let task = self.runtime.spawn(work);
        let handle = self.window;
        cx.spawn(async move |this, cx| {
            let result = match task.await {
                Ok(result) => result,
                Err(err) => {
                    tracing::error!("a background task failed: {err}");
                    return;
                }
            };
            let _ = cx.update_window(handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let _phase = watchdog::in_update();
                    then(this, result, window, cx);
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// Runs `work`; its text goes to the status line, as info or as an error.
    pub fn run_status(
        &self,
        cx: &mut Context<Self>,
        work: impl Future<Output = Result<String, String>> + Send + 'static,
    ) {
        self.run(cx, work, |this, result, _, cx| match result {
            Ok(text) => this.info(text, cx),
            Err(text) => this.error(text, cx),
        });
    }

    // ---- events -------------------------------------------------------------------------------

    // ---- status line --------------------------------------------------------------------------

    /// Writes a setting to `config.toml` and applies it.
    /// Changes the config and saves it: `self.set_config(|c| c.buffer.compact = on, cx)`.
    pub fn set_config(
        &mut self,
        change: impl FnOnce(&mut hermes_client_core::config::ClientConfig),
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.core.update_config(change) {
            self.error(format!("setting not saved: {err}"), cx);
        }
        self.apply_config(cx);
    }

    /// The config changed: everything that follows it.
    pub fn apply_config(&mut self, cx: &mut Context<Self>) {
        let old_buffer = self.config.buffer.clone();
        self.config = self.core.config();
        if self.config.buffer != old_buffer {
            self.refresh_chats();
        }
        let (keybinds, warnings) = Keybinds::from_config(&self.config.keys);
        self.keybinds = keybinds;
        if let Some(warning) = warnings.into_iter().next() {
            self.warn(warning, cx);
        }
        self.update_ptt_keys();
        self.register_global_keys(cx);
        self.apply_motion(cx);
        cx.notify();
    }

    fn apply_motion(&self, cx: &mut Context<Self>) {
        let general = &self.config.general;
        theme::set_motion_speed(general.motion_speed);
        theme::set_avatar_shape(general.avatar_shape);
        cx.set_reduce_motion(general.reduce_motion || self.system_reduce_motion);
        INFO_SECONDS.store(
            u64::from(general.status_seconds.max(1)),
            std::sync::atomic::Ordering::Relaxed,
        );
        theme::HEADING_EXTRA.store(
            self.config.font.heading_extra.clamp(0, 16),
            std::sync::atomic::Ordering::Relaxed,
        );
        crate::channel::MEDIA_SCALE.store(
            self.config.buffer.media_scale.clamp(25, 300),
            std::sync::atomic::Ordering::Relaxed,
        );
        self.smooth_scroll
            .configure(general.smooth_scroll, general.scroll_speed as f32);
    }

    /// What `inst`'s server allows (invite lifetimes, files, reactions, slow mode, pins).
    pub fn limits(&self, inst: &InstanceId) -> hermes_client_core::proto::gateway::InstanceLimits {
        self.core
            .store()
            .instance(inst)
            .map(|s| s.limits())
            .unwrap_or_default()
    }

    /// Whether animated pictures move right now. Under an open picture viewer nothing does: it
    /// covers them, and a streamed one under it would decode every frame a second time (#60).
    pub fn animating(&self) -> bool {
        self.viewer.is_none() && self.viewer_animating()
    }

    /// Whether the picture in the viewer moves.
    pub fn viewer_animating(&self) -> bool {
        let general = &self.config.general;
        general.animate_pictures && (self.focused || general.animate_in_background())
    }

    // ---- navigation ---------------------------------------------------------------------------

    // ---- drawing ------------------------------------------------------------------------------
}

/// My chosen presence as the status others see.
pub fn presence_status(presence: PresenceStatus) -> UserStatus {
    match presence {
        PresenceStatus::Online => UserStatus::Online,
        PresenceStatus::Idle => UserStatus::Idle,
        PresenceStatus::Dnd => UserStatus::Dnd,
        PresenceStatus::Invisible => UserStatus::Offline,
    }
}
