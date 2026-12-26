//! The normalized client state of one instance (PLAN.md section 14.1), built from `ready` and kept
//! current by dispatch events, plus per-channel message windows (14.4) and pending messages (14.3).

use std::collections::{BTreeMap, HashMap};

use hermes_proto::api::SearchQuery;
use hermes_proto::gateway::{
    InstanceInfo, PollUpdate, ReactionEvent, Ready, ServerEvent, SpaceSnapshot, VoiceInfo,
    VoiceStateUpdate,
};
use hermes_proto::id::Id;
use hermes_proto::models::{
    Attachment, Channel, ChannelKind, CurrentUser, CustomEmoji, Member, Message,
    NotificationSetting, PrivacySettings, ReactionSummary, ReadState, Relationship, Role, Space,
    Status, Thread, ThreadSummary, User, VoiceState,
};
use hermes_proto::permissions::{self, Permissions};

/// Messages kept per channel window.
pub const WINDOW_MAX: usize = 500;

/// Messages per history page, and what an idle window is trimmed to.
pub const PAGE: u32 = 50;
/// How long a typing indicator stays without a new `typing_start`.
pub const TYPING_MS: i64 = 10_000;
/// Windows not viewed for this long are trimmed to the last page.
pub const IDLE_WINDOW_MS: i64 = 10 * 60 * 1000;

/// `ready`/`space_create` carry at most this many members; bigger spaces load the rest over REST.
pub const SNAPSHOT_MEMBER_CAP: usize = 1000;

/// Identifies a pending message until the server assigns an ID.
pub type LocalId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingState {
    /// Waiting for the connection (sent in order on reconnect).
    Queued,
    Sending,
    /// The server takes it only from this time on (unix ms): slow mode, too many in a row.
    Later(i64),
    /// Shown dimmed in red with "Retry" / "Delete".
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMessage {
    pub local_id: LocalId,
    pub nonce: String,
    pub channel_id: Id,
    pub content: String,
    pub reply_to: Option<Id>,
    pub attachments: Vec<Attachment>,
    pub poll: Option<hermes_proto::api::NewPoll>,
    pub state: PendingState,
    /// Unix ms.
    pub created_at: i64,
}

impl PendingMessage {
    /// What is said beside one that waits, in a channel with this slow mode.
    pub fn waits(&self, slowmode_secs: u32, clock: &str, offset_secs: i64) -> Option<String> {
        match self.state {
            PendingState::Queued => Some("waiting for connection".to_owned()),
            PendingState::Later(at) => {
                let why = if slowmode_secs > 0 {
                    "slow mode"
                } else {
                    "many messages in a row"
                };
                let at = crate::time::format(at, clock, offset_secs);
                Some(format!("{why}: goes out at {at}"))
            }
            PendingState::Sending | PendingState::Failed(_) => None,
        }
    }
}

/// Where to load history from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryAnchor {
    /// The newest page (opening a channel, jump to present).
    Latest,
    /// Older messages (scrolling up).
    Before(Id),
    /// Newer messages (scrolling down after a jump).
    After(Id),
    /// Jump to a message.
    Around(Id),
}

/// A contiguous slice of a channel's history, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageWindow {
    pub messages: Vec<Message>,
    /// Always shown after `messages`.
    pub pending: Vec<PendingMessage>,
    /// Nothing older exists on the server.
    pub reached_start: bool,
    /// The window ends with the newest message, so new messages are appended live.
    pub reached_end: bool,
    /// At least one page was loaded.
    pub loaded: bool,
    /// Unix ms of the last time a UI showed this window.
    pub last_viewed: i64,
}

impl MessageWindow {
    fn position(&self, id: Id) -> Result<usize, usize> {
        self.messages.binary_search_by_key(&id, |m| m.id)
    }

    pub fn get(&self, id: Id) -> Option<&Message> {
        self.position(id).ok().map(|i| &self.messages[i])
    }

    fn get_mut(&mut self, id: Id) -> Option<&mut Message> {
        self.position(id).ok().map(|i| &mut self.messages[i])
    }

    /// Inserts or replaces a message, keeping the order.
    fn upsert(&mut self, message: Message) {
        match self.position(message.id) {
            Ok(i) => self.messages[i] = message,
            Err(i) => self.messages.insert(i, message),
        }
    }

    /// Drops the oldest messages beyond the cap.
    fn cap_start(&mut self) {
        if self.messages.len() > WINDOW_MAX {
            let extra = self.messages.len() - WINDOW_MAX;
            self.messages.drain(..extra);
            self.reached_start = false;
        }
    }

    /// Drops the newest messages beyond the cap.
    fn cap_end(&mut self) {
        if self.messages.len() > WINDOW_MAX {
            self.messages.truncate(WINDOW_MAX);
            self.reached_end = false;
        }
    }

    pub fn pending(&self, local_id: LocalId) -> Option<&PendingMessage> {
        self.pending.iter().find(|p| p.local_id == local_id)
    }
}

/// What changed, for UIs that redraw selectively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Changed {
    /// A new `ready`: everything.
    All,
    Me,
    /// The list of spaces.
    Spaces,
    Space(Id),
    /// A channel's settings or its place in the tree.
    Channel(Id),
    /// Something new was written in a channel. Apart from [`Changed::Channel`], which means its
    /// name, place or permissions and makes the views work everything out again.
    LastMessage(Id),
    Messages(Id),
    Members(Id),
    Users,
    Presence(Id),
    ReadState(Id),
    Typing(Id),
    Dms,
    VoiceStates,
    NotificationSettings,
    /// Friends and friend requests.
    Relationships,
    /// The bots of the servers, or their commands.
    Bots,
    /// What bots told me alone in a channel ([`InstanceStore::asides`]).
    Asides(Id),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceState {
    pub space: Space,
    /// Highest position first.
    pub roles: Vec<Role>,
    pub channels: BTreeMap<Id, Channel>,
    pub members: BTreeMap<Id, Member>,
    /// `members` holds the full list (from the snapshot, or over REST for big spaces).
    pub members_loaded: bool,
    /// Its own emoji, by name.
    pub emojis: Vec<CustomEmoji>,
    /// Reports waiting for me, if I moderate it.
    pub open_reports: u32,
}

impl SpaceState {
    fn new(snapshot: SpaceSnapshot) -> Self {
        let members_loaded = snapshot.members.len() < SNAPSHOT_MEMBER_CAP;
        let mut state = SpaceState {
            space: snapshot.space,
            roles: snapshot.roles,
            channels: snapshot.channels.into_iter().map(|c| (c.id, c)).collect(),
            members: snapshot
                .members
                .into_iter()
                .map(|m| (m.user.id, m))
                .collect(),
            members_loaded,
            emojis: snapshot.emojis,
            open_reports: snapshot.open_reports,
        };
        state.sort_roles();
        state
    }

    fn sort_roles(&mut self) {
        self.roles
            .sort_by(|a, b| b.position.cmp(&a.position).then(a.id.cmp(&b.id)));
    }

    pub fn role(&self, id: Id) -> Option<&Role> {
        self.roles.iter().find(|r| r.id == id)
    }
}

/// Whom a server is shown as, while its managers check its permissions (#96). Only this client
/// changes: nothing is sent to the server as them, and nothing they could see but I cannot is
/// shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewAs {
    /// These roles together, plus `@everyone` (implicit).
    Roles(Vec<Id>),
    /// This member, with their roles (and everything, if they own the server).
    Member(Id),
}

/// Who stands in for a previewed role set: never the owner, so roles alone decide.
const NOBODY: Id = Id(0);

/// Everything known about one instance.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InstanceStore {
    pub me: Option<CurrentUser>,
    pub instance: Option<InstanceInfo>,
    pub voice: Option<VoiceInfo>,
    pub spaces: BTreeMap<Id, SpaceState>,
    pub dms: BTreeMap<Id, Channel>,
    /// The threads of servers' channels I know of, by the message they start from.
    pub threads: BTreeMap<Id, Thread>,
    /// The messages threads start from, where their channel's window lacks them.
    pub thread_roots: HashMap<Id, Message>,
    pub users: HashMap<Id, User>,
    pub read_states: HashMap<Id, ReadState>,
    /// Users not listed are offline.
    pub presences: HashMap<Id, Status>,
    pub notification_settings: HashMap<Id, NotificationSetting>,
    pub windows: HashMap<Id, MessageWindow>,
    /// channel → user → expiry (Unix ms).
    pub typing: HashMap<Id, BTreeMap<Id, i64>>,
    pub voice_states: HashMap<Id, VoiceState>,
    /// My privacy settings on this instance.
    pub privacy: PrivacySettings,
    /// My friends and friend requests, by the other person.
    pub relationships: HashMap<Id, Relationship>,
    /// The bots of each server that has some.
    pub space_bots: HashMap<Id, Vec<hermes_proto::bots::SpaceBot>>,
    /// Bots I have a direct message with.
    pub dm_bots: HashMap<Id, hermes_proto::bots::BotProfile>,
    /// By channel, oldest first: my commands to bots that wait, and answers only for me.
    pub asides: HashMap<Id, Vec<crate::bots::Aside>>,
    /// People I blocked.
    pub blocked: std::collections::HashSet<Id>,
    /// Names I gave people, shown only to me.
    pub local_names: HashMap<Id, String>,
    /// Spaces shown as someone else sees them (#96), by space. Not saved: a restart ends them.
    view_as: BTreeMap<Id, ViewAs>,
    /// channel → space, for space channels.
    channel_space: HashMap<Id, Id>,
}

impl InstanceStore {
    pub fn me_id(&self) -> Option<Id> {
        self.me.as_ref().map(|m| m.user.id)
    }

    /// The largest file the server takes, in MB (as it counts them: MiB). `None` before it said.
    /// Whether what is written in this channel is end-to-end encrypted.
    pub fn channel_encrypted(&self, channel: Id) -> bool {
        let Some(c) = self.channel(channel) else {
            return false;
        };
        c.kind.is_private()
            || (c.kind.has_messages()
                && c.kind != ChannelKind::Feed
                && self
                    .instance
                    .as_ref()
                    .is_some_and(|i| i.limits.channels_encrypted))
    }

    /// Whether everything a search would look through is encrypted, so that the server can find
    /// nothing in it. DMs always are.
    pub fn search_only_sealed(&self, query: &SearchQuery) -> bool {
        match query.channel_id {
            Some(channel) => self.channel_encrypted(channel),
            None => self
                .instance
                .as_ref()
                .is_some_and(|i| i.limits.channels_encrypted),
        }
    }

    /// Whether this server can do `feature` ([`hermes_proto::compat::features`]). Servers from
    /// before the list can do none of them.
    pub fn has_feature(&self, feature: &str) -> bool {
        self.instance
            .as_ref()
            .is_some_and(|i| hermes_proto::compat::has_feature(&i.features, feature))
    }

    /// Whether this server can do things this build doesn't know about: it is newer.
    pub fn server_is_newer(&self) -> bool {
        self.instance.as_ref().is_some_and(|i| {
            i.features
                .iter()
                .any(|f| !hermes_proto::compat::features::ALL.contains(&f.as_str()))
        })
    }

    /// The longest message this server takes, in characters.
    pub fn max_message_length(&self) -> Option<u32> {
        self.instance.as_ref().map(|i| i.limits.max_message_length)
    }

    /// Why a message of `text` cannot be sent here, if it is longer than the server takes.
    /// Counted like the server does: in characters.
    pub fn message_refusal(&self, text: &str) -> Option<String> {
        let max = self.max_message_length()? as usize;
        let len = text.chars().count();
        (len > max).then(|| format!("This message is {len} characters; the limit here is {max}."))
    }

    /// What this server allows (invite lifetimes, files, reactions, slow mode, pins); before
    /// READY, the limits every server had before they could be set.
    pub fn limits(&self) -> hermes_proto::gateway::InstanceLimits {
        self.instance.as_ref().map(|i| i.limits).unwrap_or_default()
    }

    pub fn max_upload_mb(&self) -> Option<u32> {
        self.instance.as_ref().map(|i| i.limits.max_upload_mb)
    }

    /// Why a file of `size` bytes cannot be uploaded here, if it is larger than the server takes.
    /// The server refuses it anyway; this says so before it is sent.
    pub fn upload_refusal(&self, size: u64) -> Option<String> {
        let mb = self.max_upload_mb()?;
        (size > u64::from(mb) << 20).then(|| format!("Files on this server may be at most {mb} MB"))
    }

    /// Replaces everything with a fresh `ready`. Message windows are stale and get reloaded;
    /// pending messages are kept so they can still be sent.
    pub fn apply_ready(&mut self, ready: Ready) {
        let windows = std::mem::take(&mut self.windows);
        let view_as = std::mem::take(&mut self.view_as);
        *self = InstanceStore::default();
        // A reconnect keeps a preview, as long as it still makes sense (see `apply`).
        self.view_as = view_as;
        self.windows = windows
            .into_iter()
            .filter(|(_, w)| !w.pending.is_empty())
            .map(|(id, w)| {
                (
                    id,
                    MessageWindow {
                        pending: w.pending,
                        ..MessageWindow::default()
                    },
                )
            })
            .collect();
        self.users
            .insert(ready.user.user.id, ready.user.user.clone());
        self.me = Some(ready.user);
        self.privacy = ready.privacy;
        self.relationships.clear();
        for r in ready.relationships {
            self.users.insert(r.user.id, r.user.clone());
            self.relationships.insert(r.user.id, r);
        }
        self.instance = Some(ready.instance);
        self.voice = Some(ready.voice);
        for snapshot in ready.spaces {
            self.insert_space(snapshot);
        }
        for dm in ready.dms {
            self.insert_dm(dm);
        }
        for state in ready.dm_voice_states {
            self.voice_states.insert(state.user_id, state);
        }
        self.read_states = ready
            .read_states
            .into_iter()
            .map(|r| (r.channel_id, r))
            .collect();
        self.presences = ready
            .presences
            .into_iter()
            .filter(|p| p.status != Status::Offline)
            .map(|p| (p.user_id, p.status))
            .collect();
        self.notification_settings = ready
            .notification_settings
            .into_iter()
            .map(|n| (n.target_id, n))
            .collect();
        self.prune_view_as();
    }

    fn insert_space(&mut self, snapshot: SpaceSnapshot) {
        let space_id = snapshot.space.id;
        for channel in &snapshot.channels {
            self.channel_space.insert(channel.id, space_id);
        }
        for member in &snapshot.members {
            self.users.insert(member.user.id, member.user.clone());
        }
        for state in &snapshot.voice_states {
            self.voice_states.insert(state.user_id, *state);
        }
        let mut snapshot = snapshot;
        let threads = std::mem::take(&mut snapshot.threads);
        self.spaces.insert(space_id, SpaceState::new(snapshot));
        for thread in threads {
            self.insert_thread(thread);
        }
    }

    /// Takes a thread in, or its new state. `false` if it can't be one.
    pub fn insert_thread(&mut self, thread: Thread) -> bool {
        let id = thread.channel.id;
        let (Some(parent), Some(space)) = (thread.channel.parent_id, thread.channel.space_id)
        else {
            return false;
        };
        let known = self.spaces.get(&space);
        let in_channel = known.is_some_and(|s| s.channels.contains_key(&parent));
        // What I write in it is sealed for the people of its channel, so it never moves to
        // another one, whatever the server says.
        let moved = (self.threads.get(&id)).is_some_and(|t| t.channel.parent_id != Some(parent));
        let is_channel = known.is_some_and(|s| s.channels.contains_key(&id));
        if thread.channel.kind != ChannelKind::Thread || !in_channel || moved || is_channel {
            return false;
        }
        self.channel_space.insert(id, space);
        let summary = (thread.messages > 0).then_some(ThreadSummary {
            messages: thread.messages,
            last_message_id: thread.channel.last_message_id,
        });
        if let Some(root) = self.windows.get_mut(&parent).and_then(|w| w.get_mut(id)) {
            root.thread = summary;
        }
        self.threads.insert(id, thread);
        true
    }

    /// The channel whose permissions, rules and keys count for `channel`: the one a thread is
    /// in, else itself.
    pub fn ruling_channel(&self, channel: Id) -> Id {
        self.threads
            .get(&channel)
            .and_then(|t| t.channel.parent_id)
            .unwrap_or(channel)
    }

    pub fn threads_of(&self, channel: Id) -> impl Iterator<Item = &Thread> {
        self.threads
            .values()
            .filter(move |t| t.channel.parent_id == Some(channel))
    }

    /// Whether I follow a thread: I wrote or was mentioned in it, opened it, or it answers me.
    pub fn follows(&self, thread: Id) -> bool {
        self.read_states.contains_key(&thread)
    }

    /// The message a thread starts from, if it was loaded.
    pub fn thread_root(&self, thread: Id) -> Option<&Message> {
        self.window(self.ruling_channel(thread))
            .and_then(|w| w.get(thread))
            .or_else(|| self.thread_roots.get(&thread))
    }

    fn remove_threads(&mut self, gone: impl Fn(&Channel) -> bool) {
        let ids: Vec<Id> = (self.threads.values())
            .filter(|t| gone(&t.channel))
            .map(|t| t.channel.id)
            .collect();
        for id in ids {
            self.threads.remove(&id);
            self.thread_roots.remove(&id);
            self.remove_channel_data(id);
        }
    }

    fn insert_dm(&mut self, dm: Channel) {
        for user in &dm.recipients {
            self.users.insert(user.id, user.clone());
        }
        self.dms.insert(dm.id, dm);
    }

    /// The full member list of a space (from REST).
    pub fn set_members(&mut self, space: Id, members: Vec<Member>) -> bool {
        let Some(state) = self.spaces.get_mut(&space) else {
            return false;
        };
        for m in &members {
            self.users.insert(m.user.id, m.user.clone());
        }
        state.members = members.into_iter().map(|m| (m.user.id, m)).collect();
        state.members_loaded = true;
        true
    }

    pub fn channel(&self, id: Id) -> Option<&Channel> {
        match self.channel_space.get(&id) {
            Some(space) => {
                let channel = self.spaces.get(space)?.channels.get(&id);
                channel.or_else(|| Some(&self.threads.get(&id)?.channel))
            }
            None => self.dms.get(&id),
        }
    }

    fn channel_mut(&mut self, id: Id) -> Option<&mut Channel> {
        match self.channel_space.get(&id) {
            Some(space) => match self.threads.get_mut(&id) {
                Some(thread) => Some(&mut thread.channel),
                None => self.spaces.get_mut(space)?.channels.get_mut(&id),
            },
            None => self.dms.get_mut(&id),
        }
    }

    /// Writes channel moves (from [`crate::view::move_channel`]) into the store all at once,
    /// before the server confirms them: the server sends one `channel_update` per channel, and
    /// applied one by one they would show the list half moved. Returns the channels as they
    /// were, for [`Self::restore_channels`] when the server refuses.
    pub fn apply_channel_moves(
        &mut self,
        moves: &[hermes_proto::api::ChannelPosition],
    ) -> (Vec<Channel>, Vec<Changed>) {
        let mut old = Vec::new();
        let mut changed = Vec::new();
        for p in moves {
            let Some(space) = self.space_of(p.id) else {
                continue;
            };
            let Some(channel) = self.channel_mut(p.id) else {
                continue;
            };
            old.push(channel.clone());
            channel.position = p.position;
            if let Some(parent) = p.parent_id {
                channel.parent_id = parent;
            }
            changed.extend([Changed::Channel(p.id), Changed::Space(space)]);
        }
        (old, changed)
    }

    /// Puts back channels taken from [`Self::apply_channel_moves`] (ones deleted since stay
    /// deleted).
    pub fn restore_channels(&mut self, old: Vec<Channel>) -> Vec<Changed> {
        let mut changed = Vec::new();
        for channel in old {
            let (id, space) = (channel.id, self.space_of(channel.id));
            if let Some(here) = self.channel_mut(id) {
                *here = channel;
                changed.push(Changed::Channel(id));
                changed.extend(space.map(Changed::Space));
            }
        }
        changed
    }

    /// The space of a space channel (`None` for DMs and unknown channels).
    pub fn space_of(&self, channel: Id) -> Option<Id> {
        self.channel_space.get(&channel).copied()
    }

    pub fn user(&self, id: Id) -> Option<&User> {
        self.users.get(&id)
    }

    pub fn member(&self, space: Id, user: Id) -> Option<&Member> {
        self.spaces.get(&space)?.members.get(&user)
    }

    pub fn status(&self, user: Id) -> Status {
        self.presences
            .get(&user)
            .copied()
            .unwrap_or(Status::Offline)
    }

    /// Display name in a space (nickname, display name, username) or globally.
    pub fn display_name(&self, space: Option<Id>, user: Id) -> String {
        if let Some(name) = self.local_names.get(&user) {
            return name.clone();
        }
        if let Some(member) = space.and_then(|s| self.member(s, user)) {
            if let Some(nick) = &member.nickname {
                return nick.clone();
            }
            return member.user.name().to_owned();
        }
        self.user(user)
            .map_or_else(|| format!("user {user}"), |u| u.name().to_owned())
    }

    /// Who wrote a message. A webhook has the name it posted under, and is nobody in `users`.
    pub fn author_name(&self, space: Option<Id>, message: &Message) -> String {
        if message.webhook {
            message.author.name().to_owned()
        } else {
            self.display_name(space, message.author.id)
        }
    }

    /// Remembers a message's author; whether that was news.
    fn learn_author(&mut self, message: &Message) -> bool {
        let author = &message.author;
        if message.webhook || self.users.get(&author.id) == Some(author) {
            return false;
        }
        self.users.insert(author.id, author.clone());
        true
    }

    /// Whether only webhooks write in the channel.
    pub fn is_feed(&self, channel: Id) -> bool {
        self.channel(channel)
            .is_some_and(|c| c.kind == ChannelKind::Feed)
    }

    /// My permissions in a space (`channel = None`) or a channel, as whoever the space is
    /// previewed as ([`ViewAs`]). Until the member list is loaded, only `@everyone` is counted
    /// (owners always have everything).
    pub fn permissions(&self, space: Id, channel: Option<Id>) -> Permissions {
        let (Some(member), Some(state)) = (self.acting_member(space), self.spaces.get(&space))
        else {
            return Permissions::empty();
        };
        let channel = channel.and_then(|c| state.channels.get(&self.ruling_channel(c)));
        permissions::compute(&state.space, &state.roles, &member, channel)
    }

    /// [`InstanceStore::permissions`] as I really am, whatever the preview.
    pub fn own_permissions(&self, space: Id, channel: Option<Id>) -> Permissions {
        let (Some(member), Some(state)) = (self.own_member(space), self.spaces.get(&space)) else {
            return Permissions::empty();
        };
        let channel = channel.and_then(|c| state.channels.get(&self.ruling_channel(c)));
        permissions::compute(&state.space, &state.roles, &member, channel)
    }

    /// Me as a member of `space`: without roles until the member list is loaded.
    fn own_member(&self, space: Id) -> Option<Member> {
        let me = self.me.as_ref()?;
        let state = self.spaces.get(&space)?;
        Some(state.members.get(&me.user.id).cloned().unwrap_or(Member {
            space_id: space,
            user: me.user.clone(),
            nickname: None,
            role_ids: Vec::new(),
            joined_at: 0,
            timeout_until: None,
        }))
    }

    /// Whom permissions in `space` are worked out for: me, or whoever it is previewed as.
    pub fn acting_member(&self, space: Id) -> Option<Member> {
        let mut member = self.own_member(space)?;
        match self.view_as.get(&space) {
            None => {}
            Some(ViewAs::Roles(roles)) => {
                member.user.id = NOBODY;
                member.role_ids = roles.clone();
            }
            Some(ViewAs::Member(user)) => {
                let state = self.spaces.get(&space)?;
                member.user.id = *user;
                member.role_ids = state
                    .members
                    .get(user)
                    .map(|m| m.role_ids.clone())
                    .unwrap_or_default();
            }
        }
        Some(member)
    }

    /// Whom `space` is previewed as, if anyone.
    pub fn view_as(&self, space: Id) -> Option<&ViewAs> {
        self.view_as.get(&space)
    }

    /// Whether I may preview `space` as someone else: Manage Roles (or Administrator) as I
    /// really am.
    pub fn can_view_as(&self, space: Id) -> bool {
        self.own_permissions(space, None)
            .intersects(Permissions::MANAGE_ROLES | Permissions::ADMINISTRATOR)
    }

    /// Starts showing `space` as `view` sees it (`None` stops). Refused (`false`) for someone
    /// who may not, or for roles and members the space does not have.
    pub fn set_view_as(&mut self, space: Id, view: Option<ViewAs>) -> bool {
        let Some(view) = view else {
            return self.view_as.remove(&space).is_some();
        };
        if !self.can_view_as(space) {
            return false;
        }
        self.view_as.insert(space, view);
        !self.prune_view_as().contains(&space)
    }

    /// Ends previews that no longer make sense: the space went, I lost Manage Roles, the member
    /// left, or every previewed role was deleted. Returns the spaces whose preview ended.
    fn prune_view_as(&mut self) -> Vec<Id> {
        let mut ended = Vec::new();
        let spaces: Vec<Id> = self.view_as.keys().copied().collect();
        for space in spaces {
            let keep = self.can_view_as(space)
                && match self.view_as.get_mut(&space) {
                    Some(ViewAs::Roles(roles)) => {
                        let state = &self.spaces[&space];
                        roles.retain(|r| state.role(*r).is_some_and(|role| !role.is_everyone()));
                        roles.sort();
                        roles.dedup();
                        // `@everyone` alone (an empty list) is a preview too.
                        true
                    }
                    Some(ViewAs::Member(user)) => self.spaces[&space].members.contains_key(user),
                    None => false,
                };
            if !keep {
                self.view_as.remove(&space);
                ended.push(space);
            }
        }
        ended
    }

    /// My permissions in any channel, DMs included.
    pub fn channel_permissions(&self, channel: Id) -> Permissions {
        match self.space_of(channel) {
            Some(space) => {
                let mut perms = self.permissions(space, Some(channel));
                if self.is_feed(channel) {
                    perms.remove(Permissions::SEND_MESSAGES);
                }
                perms
            }
            None if self.dms.contains_key(&channel) => Permissions::DM_RECIPIENT,
            None => Permissions::empty(),
        }
    }

    /// Whether the channel has messages newer than my read marker.
    pub fn unread(&self, channel: Id) -> bool {
        let Some(c) = self.channel(channel) else {
            return false;
        };
        let Some(last) = c.last_message_id.filter(|_| crate::view::has_chat(c.kind)) else {
            return false;
        };
        // My own newest message (sent from another device) is read here too.
        let mine = self
            .windows
            .get(&channel)
            .and_then(|w| w.get(last))
            .is_some_and(|m| Some(m.author.id) == self.me_id());
        let read = self.read_states.get(&channel).map(|r| r.last_read_id);
        // A thread I don't follow is never new to me.
        let new = match read {
            Some(read) => read < last,
            None => c.kind != ChannelKind::Thread,
        };
        !mine && new
    }

    /// What to mark read up to while the channel is open at its newest messages: the newest one
    /// loaded, or the channel's last message when that is newer. The server's last message can be
    /// one the window never gets (or the window is empty), and marking only what was loaded left
    /// the channel unread for good. `None` until the newest messages are loaded, or when nothing
    /// is left to mark.
    pub fn read_up_to(&self, channel: Id) -> Option<Id> {
        let window = self.window(channel).filter(|w| w.reached_end)?;
        let loaded = window
            .messages
            .iter()
            .rev()
            .find(|m| !m.deleted)
            .map(|m| m.id);
        let last = loaded.max(self.channel(channel).and_then(|c| c.last_message_id))?;
        let read = self.read_states.get(&channel).map(|r| r.last_read_id);
        (read < Some(last)).then_some(last)
    }

    /// Read marks the server may not know (not sent yet, or kept on this device): a channel is
    /// read up to the newer of the two.
    pub fn merge_read_marks(&mut self, marks: &[(Id, Id)]) {
        for &(channel, message) in marks {
            let last = self.channel(channel).and_then(|c| c.last_message_id);
            let state = self.read_states.entry(channel).or_insert(ReadState {
                channel_id: channel,
                last_read_id: Id(0),
                mention_count: 0,
            });
            if state.last_read_id < message {
                state.last_read_id = message;
                // Mentions may be newer than the mark; read to the end, none are left.
                if last.is_none_or(|last| message >= last) {
                    state.mention_count = 0;
                }
            }
        }
    }

    pub fn mention_count(&self, channel: Id) -> u32 {
        if self
            .channel(channel)
            .is_some_and(|c| !crate::view::has_chat(c.kind))
        {
            return 0;
        }
        self.read_states
            .get(&channel)
            .map_or(0, |r| r.mention_count)
    }

    /// Whether `message` mentions me (directly, through one of my roles, or @everyone/@here).
    pub fn mentions_me(&self, message: &Message) -> bool {
        let Some(me) = self.me_id() else {
            return false;
        };
        let m = &message.mentions;
        if m.everyone || m.here || m.users.contains(&me) {
            return true;
        }
        self.space_of(message.channel_id)
            .and_then(|s| self.member(s, me))
            .is_some_and(|member| member.role_ids.iter().any(|r| m.roles.contains(r)))
    }

    /// Users typing in a channel right now (not me), oldest first.
    pub fn typing(&self, channel: Id, now: i64) -> Vec<Id> {
        self.typing.get(&channel).map_or_else(Vec::new, |users| {
            users
                .iter()
                .filter(|&(_, &until)| until > now)
                .map(|(&u, _)| u)
                .collect()
        })
    }

    /// Removes expired typing entries; returns the channels that changed.
    pub fn expire_typing(&mut self, now: i64) -> Vec<Id> {
        let mut changed = Vec::new();
        self.typing.retain(|&channel, users| {
            let before = users.len();
            users.retain(|_, until| *until > now);
            if users.len() != before {
                changed.push(channel);
            }
            !users.is_empty()
        });
        changed
    }

    pub fn window(&self, channel: Id) -> Option<&MessageWindow> {
        self.windows.get(&channel)
    }

    pub fn window_mut(&mut self, channel: Id) -> &mut MessageWindow {
        self.windows.entry(channel).or_default()
    }

    /// Puts a loaded page of history into the channel's window.
    pub fn merge_history(
        &mut self,
        channel: Id,
        anchor: HistoryAnchor,
        page: Vec<Message>,
        limit: u32,
    ) {
        for m in &page {
            self.learn_author(m);
        }
        let full = page.len() >= limit as usize;
        let newest = self.channel(channel).and_then(|c| c.last_message_id);
        let window = self.window_mut(channel);
        window.loaded = true;
        match anchor {
            HistoryAnchor::Latest => {
                // Messages that arrived live while the page was loading are newer than it.
                let newest_in_page = page.last().map(|m| m.id);
                let live: Vec<Message> = std::mem::take(&mut window.messages)
                    .into_iter()
                    .filter(|m| newest_in_page.is_none_or(|n| m.id > n))
                    .collect();
                window.messages = page;
                for m in live {
                    window.upsert(m);
                }
                window.reached_end = true;
                window.reached_start = !full;
                window.cap_start();
            }
            HistoryAnchor::Before(_) => {
                for m in page {
                    window.upsert(m);
                }
                window.reached_start = !full;
                window.cap_end();
            }
            HistoryAnchor::After(_) => {
                for m in page {
                    window.upsert(m);
                }
                if !full {
                    window.reached_end = true;
                }
                window.cap_start();
            }
            HistoryAnchor::Around(_) => {
                window.messages = page;
                window.reached_start = false;
                window.reached_end = match (newest, window.messages.last()) {
                    (None, _) => true,
                    (Some(newest), Some(last)) => last.id >= newest,
                    (Some(_), None) => false,
                };
            }
        }
    }

    /// Every message that has not gone out, in the order they were written.
    pub fn unsent(&self) -> Vec<&PendingMessage> {
        let mut all: Vec<_> = self.windows.values().flat_map(|w| &w.pending).collect();
        all.sort_by_key(|p| (p.created_at, p.local_id));
        all
    }

    /// Adds a pending message at the bottom of its channel.
    pub fn add_pending(&mut self, pending: PendingMessage) {
        self.window_mut(pending.channel_id).pending.push(pending);
    }

    pub fn pending_mut(&mut self, channel: Id, local_id: LocalId) -> Option<&mut PendingMessage> {
        self.windows
            .get_mut(&channel)?
            .pending
            .iter_mut()
            .find(|p| p.local_id == local_id)
    }

    pub fn remove_pending(&mut self, channel: Id, local_id: LocalId) -> Option<PendingMessage> {
        let window = self.windows.get_mut(&channel)?;
        let i = window.pending.iter().position(|p| p.local_id == local_id)?;
        Some(window.pending.remove(i))
    }

    /// The server accepted a pending message (REST response): replace it with the real one.
    pub fn resolve_pending(&mut self, local_id: LocalId, message: Message) {
        let channel = message.channel_id;
        self.remove_pending(channel, local_id);
        // The answer to the request can be here before the gateway's event: without this the
        // channel would look unread, and be marked read once more.
        self.read_by_writing(channel, message.id);
        self.insert_message(message);
    }

    /// My own message is in the channel: it is read up to there (the server sees it so too).
    fn read_by_writing(&mut self, channel: Id, message: Id) {
        let state = self.read_states.entry(channel).or_insert(ReadState {
            channel_id: channel,
            last_read_id: message,
            mention_count: 0,
        });
        state.last_read_id = state.last_read_id.max(message);
        state.mention_count = 0;
    }

    /// Adds a new message to its window (if the window is live) and updates the channel.
    /// Whether it told something new about its author.
    fn insert_message(&mut self, message: Message) -> bool {
        let channel_id = message.channel_id;
        let news = self.learn_author(&message);
        if let Some(channel) = self.channel_mut(channel_id)
            && channel.last_message_id.is_none_or(|l| l < message.id)
        {
            channel.last_message_id = Some(message.id);
        }
        // A window that is still loading keeps live messages too (see `merge_history`).
        if let Some(window) = self.windows.get_mut(&channel_id)
            && (!window.loaded || window.reached_end)
            && window.get(message.id).is_none()
        {
            window.upsert(message);
            window.cap_start();
        }
        news
    }

    /// Trims windows not viewed for 10 minutes (except `keep`) to the last page.
    pub fn trim_windows(&mut self, now: i64, keep: &[Id]) -> Vec<Id> {
        let mut trimmed = Vec::new();
        for (&channel, window) in &mut self.windows {
            if keep.contains(&channel) || now - window.last_viewed < IDLE_WINDOW_MS {
                continue;
            }
            if window.reached_end && window.messages.len() > PAGE as usize {
                let extra = window.messages.len() - PAGE as usize;
                window.messages.drain(..extra);
                window.reached_start = false;
                trimmed.push(channel);
            } else if !window.reached_end && window.loaded {
                // A window in the middle of history is dropped; reopening loads the latest.
                window.messages.clear();
                window.loaded = false;
                trimmed.push(channel);
            }
        }
        trimmed
    }

    fn update_message(&mut self, message: Message) -> bool {
        self.learn_author(&message);
        let Some(window) = self.windows.get_mut(&message.channel_id) else {
            return false;
        };
        let Some(old) = window.get_mut(message.id) else {
            return false;
        };
        // Broadcast updates always say `me: false`; keep our own flags.
        let mut message = message;
        for r in &mut message.reactions {
            r.me = old.reactions.iter().any(|o| o.emoji == r.emoji && o.me);
        }
        if let (Some(poll), Some(old)) = (&mut message.poll, &mut old.poll) {
            poll.mine = std::mem::take(&mut old.mine);
        }
        *old = message;
        true
    }

    fn poll_update(&mut self, update: PollUpdate) -> bool {
        let poll = self
            .windows
            .get_mut(&update.channel_id)
            .and_then(|w| w.get_mut(update.message_id))
            .and_then(|m| m.poll.as_mut())
            .filter(|poll| poll.votes.len() == update.votes.len());
        let Some(poll) = poll else {
            return false;
        };
        poll.votes = update.votes;
        poll.voters = update.voters;
        poll.closes_at = update.closes_at;
        if let Some(mine) = update.mine {
            poll.mine = mine;
        }
        true
    }

    fn delete_message(&mut self, channel: Id, id: Id) -> bool {
        let Some(m) = self.windows.get_mut(&channel).and_then(|w| w.get_mut(id)) else {
            return false;
        };
        m.deleted = true;
        m.content.clear();
        m.pinned = false;
        m.attachments.clear();
        m.poll = None;
        m.controls.clear();
        m.reactions.clear();
        m.mentions = Default::default();
        true
    }

    fn react(&mut self, r: &ReactionEvent, add: bool) -> bool {
        let me = self.me_id() == Some(r.user_id);
        let Some(m) = self
            .windows
            .get_mut(&r.channel_id)
            .and_then(|w| w.get_mut(r.message_id))
        else {
            return false;
        };
        match m.reactions.iter().position(|s| s.emoji == r.emoji) {
            Some(i) if add => {
                let summary = &mut m.reactions[i];
                if !(me && summary.me) {
                    summary.count += 1;
                }
                summary.me |= me;
            }
            Some(i) => {
                let summary = &mut m.reactions[i];
                summary.count = summary.count.saturating_sub(1);
                if me {
                    summary.me = false;
                }
                if summary.count == 0 {
                    m.reactions.remove(i);
                }
            }
            None if add => m.reactions.push(ReactionSummary {
                emoji: r.emoji.clone(),
                count: 1,
                me,
            }),
            None => return false,
        }
        true
    }

    fn update_user_everywhere(&mut self, user: &User) {
        self.users.insert(user.id, user.clone());
        if let Some(r) = self.relationships.get_mut(&user.id) {
            r.user = user.clone();
        }
        if let Some(me) = &mut self.me
            && me.user.id == user.id
        {
            me.user = user.clone();
        }
        for state in self.spaces.values_mut() {
            if let Some(m) = state.members.get_mut(&user.id) {
                m.user = user.clone();
            }
        }
        for dm in self.dms.values_mut() {
            for r in &mut dm.recipients {
                if r.id == user.id {
                    *r = user.clone();
                }
            }
        }
    }

    fn remove_channel_data(&mut self, channel: Id) {
        self.windows.remove(&channel);
        self.typing.remove(&channel);
        self.read_states.remove(&channel);
        self.channel_space.remove(&channel);
    }

    /// Applies a dispatch event. `now` is Unix ms (for typing).
    pub fn apply(&mut self, event: ServerEvent, now: i64) -> Vec<Changed> {
        let mut changed = self.apply_event(event, now);
        if !self.view_as.is_empty() {
            for space in self.prune_view_as() {
                changed.push(Changed::Space(space));
                changed.push(Changed::Members(space));
            }
        }
        changed
    }

    fn apply_event(&mut self, event: ServerEvent, now: i64) -> Vec<Changed> {
        use Changed as C;
        match event {
            ServerEvent::Hello { .. }
            | ServerEvent::HeartbeatAck {}
            | ServerEvent::Resumed {}
            | ServerEvent::InvalidSession { .. } => vec![],
            ServerEvent::Ready(ready) => {
                self.apply_ready(*ready);
                vec![C::All]
            }
            ServerEvent::MessageCreate(message) => {
                let channel = message.channel_id;
                let me = self.me_id();
                let mut changed = vec![C::Messages(channel), C::LastMessage(channel)];
                if let Some(nonce) = &message.nonce
                    && let Some(window) = self.windows.get_mut(&channel)
                {
                    window.pending.retain(|p| &p.nonce != nonce);
                }
                if let Some(users) = self.typing.get_mut(&channel)
                    && users.remove(&message.author.id).is_some()
                {
                    changed.push(C::Typing(channel));
                }
                if Some(message.author.id) == me {
                    self.read_by_writing(channel, message.id);
                    changed.push(C::ReadState(channel));
                } else if self.mentions_me(&message) {
                    let state = self.read_states.entry(channel).or_insert(ReadState {
                        channel_id: channel,
                        last_read_id: Id(0),
                        mention_count: 0,
                    });
                    if state.last_read_id < message.id {
                        state.mention_count += 1;
                        changed.push(C::ReadState(channel));
                    }
                }
                if self.insert_message(message) {
                    changed.push(C::Users);
                }
                changed
            }
            ServerEvent::MessageUpdate(message) => {
                let channel = message.channel_id;
                if self.update_message(message) {
                    vec![C::Messages(channel)]
                } else {
                    vec![]
                }
            }
            ServerEvent::MessageDelete { id, channel_id } => {
                if self.delete_message(channel_id, id) {
                    vec![C::Messages(channel_id)]
                } else {
                    vec![]
                }
            }
            ServerEvent::MessageDeleteBulk { ids, channel_id } => {
                let mut any = false;
                for id in ids {
                    any |= self.delete_message(channel_id, id);
                }
                if any {
                    vec![C::Messages(channel_id)]
                } else {
                    vec![]
                }
            }
            ServerEvent::ReactionAdd(r) => {
                if self.react(&r, true) {
                    vec![C::Messages(r.channel_id)]
                } else {
                    vec![]
                }
            }
            ServerEvent::ReactionRemove(r) => {
                if self.react(&r, false) {
                    vec![C::Messages(r.channel_id)]
                } else {
                    vec![]
                }
            }
            ServerEvent::PollUpdate(update) => {
                let channel = update.channel_id;
                if self.poll_update(update) {
                    vec![C::Messages(channel)]
                } else {
                    vec![]
                }
            }
            ServerEvent::TypingStart {
                channel_id,
                user_id,
                ..
            } => {
                if Some(user_id) == self.me_id() {
                    return vec![];
                }
                self.typing
                    .entry(channel_id)
                    .or_default()
                    .insert(user_id, now + TYPING_MS);
                vec![C::Typing(channel_id)]
            }
            ServerEvent::ReadStateUpdate(state) => {
                // Often the echo of what this device just sent.
                let channel = state.channel_id;
                if self.read_states.get(&channel) == Some(&state) {
                    return vec![];
                }
                self.read_states.insert(channel, state);
                vec![C::ReadState(channel)]
            }
            ServerEvent::ChannelCreate(mut channel) | ServerEvent::ChannelUpdate(mut channel) => {
                let id = channel.id;
                match channel.space_id {
                    Some(space) => {
                        let Some(state) = self.spaces.get_mut(&space) else {
                            return vec![];
                        };
                        // A channel stays what it is: an encrypted one never becomes a feed.
                        if let Some(old) = state.channels.get(&id) {
                            channel.kind = old.kind;
                        }
                        state.channels.insert(id, channel);
                        self.channel_space.insert(id, space);
                        vec![C::Channel(id), C::Space(space)]
                    }
                    None => {
                        self.insert_dm(channel);
                        vec![C::Channel(id), C::Dms]
                    }
                }
            }
            ServerEvent::ThreadUpdate(thread) => {
                let id = thread.channel.id;
                let parent = thread.channel.parent_id;
                match parent {
                    Some(parent) if self.insert_thread(thread) => {
                        vec![C::Channel(id), C::Channel(parent), C::Messages(parent)]
                    }
                    _ => vec![],
                }
            }
            ServerEvent::ChannelDelete { id, space_id } => {
                self.remove_threads(|c| c.parent_id == Some(id));
                if let Some(state) = self.spaces.get_mut(&space_id) {
                    state.channels.remove(&id);
                }
                self.remove_channel_data(id);
                // I may only have lost sight of it, and hear no more of who leaves.
                self.voice_states.retain(|_, v| v.channel_id != id);
                vec![C::Channel(id), C::Space(space_id)]
            }
            ServerEvent::SpaceCreate(snapshot) => {
                let id = snapshot.space.id;
                self.insert_space(*snapshot);
                vec![C::Spaces, C::Space(id)]
            }
            ServerEvent::SpaceUpdate(space) => {
                let id = space.id;
                match self.spaces.get_mut(&id) {
                    Some(state) => {
                        state.space = space;
                        vec![C::Space(id)]
                    }
                    None => vec![],
                }
            }
            ServerEvent::SpaceDelete { id } => {
                self.remove_threads(|c| c.space_id == Some(id));
                if let Some(state) = self.spaces.remove(&id) {
                    for channel in state.channels.keys() {
                        self.remove_channel_data(*channel);
                    }
                }
                vec![C::Spaces, C::Space(id)]
            }
            ServerEvent::RoleCreate(role) | ServerEvent::RoleUpdate(role) => {
                let space = role.space_id;
                let Some(state) = self.spaces.get_mut(&space) else {
                    return vec![];
                };
                match state.roles.iter_mut().find(|r| r.id == role.id) {
                    Some(r) => *r = role,
                    None => state.roles.push(role),
                }
                state.sort_roles();
                vec![C::Space(space), C::Members(space)]
            }
            ServerEvent::ReportsOpen { space_id, open } => {
                if let Some(state) = self.spaces.get_mut(&space_id) {
                    state.open_reports = open;
                }
                vec![C::Space(space_id)]
            }
            ServerEvent::SpaceEmojisUpdate { space_id, emojis } => {
                let Some(state) = self.spaces.get_mut(&space_id) else {
                    return vec![];
                };
                state.emojis = emojis;
                // Messages written with them are drawn again.
                vec![C::Space(space_id)]
            }
            ServerEvent::RoleDelete { id, space_id } => {
                let Some(state) = self.spaces.get_mut(&space_id) else {
                    return vec![];
                };
                state.roles.retain(|r| r.id != id);
                for m in state.members.values_mut() {
                    m.role_ids.retain(|&r| r != id);
                }
                vec![C::Space(space_id), C::Members(space_id)]
            }
            ServerEvent::MemberAdd(member) | ServerEvent::MemberUpdate(member) => {
                let space = member.space_id;
                self.users.insert(member.user.id, member.user.clone());
                let Some(state) = self.spaces.get_mut(&space) else {
                    return vec![];
                };
                state.members.insert(member.user.id, member);
                vec![C::Members(space)]
            }
            ServerEvent::MemberRemove { space_id, user_id } => {
                if let Some(state) = self.spaces.get_mut(&space_id) {
                    state.members.remove(&user_id);
                }
                vec![C::Members(space_id)]
            }
            ServerEvent::UserUpdate(user) => {
                let me = self.me_id() == Some(user.id);
                self.update_user_everywhere(&user);
                if me {
                    vec![C::Users, C::Me]
                } else {
                    vec![C::Users]
                }
            }
            ServerEvent::PresenceUpdate(p) => {
                if p.status == Status::Offline {
                    self.presences.remove(&p.user_id);
                } else {
                    self.presences.insert(p.user_id, p.status);
                }
                vec![C::Presence(p.user_id)]
            }
            ServerEvent::VoiceStateUpdate(update) => {
                match update {
                    VoiceStateUpdate::Joined(state) => {
                        self.voice_states.insert(state.user_id, state);
                    }
                    VoiceStateUpdate::Left { user_id, .. } => {
                        self.voice_states.remove(&user_id);
                    }
                }
                vec![C::VoiceStates]
            }
            ServerEvent::CallRing { .. }
            | ServerEvent::CallRingStop { .. }
            | ServerEvent::CallDeclined { .. } => vec![],
            ServerEvent::DmCreate(dm) | ServerEvent::DmUpdate(dm) => {
                let id = dm.id;
                self.insert_dm(dm);
                vec![C::Dms, C::Channel(id)]
            }
            ServerEvent::DmDelete { id } => {
                self.dms.remove(&id);
                self.remove_channel_data(id);
                vec![C::Dms, C::Channel(id)]
            }
            ServerEvent::NotificationSettingsUpdate(setting) => {
                self.notification_settings
                    .insert(setting.target_id, setting);
                vec![C::NotificationSettings]
            }
            ServerEvent::NotificationSettingsDelete { target_id } => {
                self.notification_settings.remove(&target_id);
                vec![C::NotificationSettings]
            }
            ServerEvent::InstanceUpdate(instance) => {
                self.instance = Some(instance);
                vec![Changed::Spaces]
            }
            ServerEvent::PrivacyUpdate(privacy) => {
                self.privacy = privacy;
                vec![C::Me]
            }
            ServerEvent::RelationshipUpdate(r) => {
                self.users.insert(r.user.id, r.user.clone());
                self.relationships.insert(r.user.id, r);
                vec![C::Relationships]
            }
            ServerEvent::RelationshipRemove { user_id } => {
                self.relationships.remove(&user_id);
                vec![C::Relationships]
            }
            // Handled before this: public keys are not part of the store.
            ServerEvent::DevicesUpdate { .. }
            | ServerEvent::ChannelKeyRequest(_)
            | ServerEvent::ChannelKeysDelivered { .. }
            | ServerEvent::ChannelKeyDeclined { .. }
            | ServerEvent::ChannelKeyEpoch { .. }
            | ServerEvent::KeyLinkUpdate { .. }
            | ServerEvent::SpaceBotsUpdate { .. }
            | ServerEvent::BotReply(_)
            | ServerEvent::BotUpdate {}
            | ServerEvent::BotCall(_)
            | ServerEvent::BotEvent(_)
            | ServerEvent::BotRead(_) => vec![],
        }
    }

    /// Channels of a DM that are 1:1 (for naming): the other recipient.
    pub fn dm_partner<'a>(&self, dm: &'a Channel) -> Option<&'a User> {
        if dm.kind != ChannelKind::Dm {
            return None;
        }
        let me = self.me_id();
        dm.recipients.iter().find(|u| Some(u.id) != me)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hermes_proto::gateway::InstanceLimits;
    use hermes_proto::models::{Mentions, MessageKind, Presence};

    pub fn user(id: u64, name: &str) -> User {
        User {
            id: Id(id),
            username: name.into(),
            discriminator: None,
            display_name: None,
            avatar: None,
            status_text: None,
            banner: None,
            bot: None,
        }
    }

    pub fn channel(id: u64, space: Option<u64>, kind: ChannelKind, name: &str) -> Channel {
        Channel {
            id: Id(id),
            space_id: space.map(Id),
            kind,
            parent_id: None,
            name: Some(name.into()),
            topic: None,
            position: 0,
            bitrate: None,
            user_limit: None,
            slowmode_secs: 0,
            overrides: vec![],
            recipients: vec![],
            owner_id: None,
            last_message_id: None,
            request: false,
        }
    }

    pub fn message(id: u64, channel: u64, author: &User, content: &str) -> Message {
        Message {
            id: Id(id),
            channel_id: Id(channel),
            author: author.clone(),
            content: content.into(),
            reply_to: None,
            edited_at: None,
            deleted: false,
            pinned: false,
            kind: MessageKind::Default,
            attachments: vec![],
            reactions: vec![],
            mentions: Mentions::default(),
            poll: None,
            thread: None,
            webhook: false,
            nonce: None,
            e2ee: None,
            lock: Default::default(),
            message_key: None,
            controls: Vec::new(),
        }
    }

    /// Space 10 (`@everyone` = role 10) owned by user 2 with `#general` (11); I am user 1.
    pub fn ready() -> Ready {
        let me = user(1, "me");
        Ready {
            session_id: "s".into(),
            user: CurrentUser {
                user: me,
                instance_admin: false,
                instance_owner: false,
            },
            spaces: vec![SpaceSnapshot {
                space: Space {
                    id: Id(10),
                    name: "Friends".into(),
                    description: None,
                    icon: None,
                    owner_id: Id(2),
                    afk: None,
                },
                roles: vec![Role {
                    id: Id(10),
                    space_id: Id(10),
                    name: "@everyone".into(),
                    color: None,
                    hoist: false,
                    mentionable: false,
                    position: 0,
                    permissions: Permissions::DEFAULT_EVERYONE,
                }],
                channels: vec![channel(11, Some(10), ChannelKind::Text, "general")],
                members: vec![],
                emojis: vec![],
                threads: vec![],
                open_reports: 0,
                voice_states: vec![],
            }],
            dms: vec![],
            read_states: vec![],
            presences: vec![Presence {
                user_id: Id(2),
                status: Status::Online,
            }],
            notification_settings: vec![],
            dm_voice_states: vec![],
            relationships: vec![],
            privacy: Default::default(),
            voice: VoiceInfo {
                enabled: true,
                quic_port: Some(7700),
                cert_sha256: None,
            },
            instance: InstanceInfo {
                name: "Test".into(),
                limits: InstanceLimits::default(),
                features: Vec::new(),
                deletion_grace_days: 0,
                email: Default::default(),
            },
        }
    }

    fn store() -> InstanceStore {
        let mut s = InstanceStore::default();
        s.apply_ready(ready());
        s
    }

    fn live_window(s: &mut InstanceStore, channel: u64) {
        s.merge_history(Id(channel), HistoryAnchor::Latest, vec![], PAGE);
    }

    #[test]
    fn search_stays_on_the_device_only_where_everything_is_sealed() {
        let mut s = store();
        let query = SearchQuery {
            q: "soup".into(),
            space_id: None,
            channel_id: None,
            author_id: None,
            before: None,
            limit: None,
            ..SearchQuery::default()
        };
        assert!(!s.search_only_sealed(&query));
        s.instance.as_mut().unwrap().limits.channels_encrypted = true;
        assert!(s.search_only_sealed(&query));
    }

    #[test]
    fn uploads_follow_the_servers_limit() {
        assert_eq!(InstanceStore::default().upload_refusal(u64::MAX), None);
        let s = store();
        assert_eq!(s.max_upload_mb(), Some(25));
        assert_eq!(s.upload_refusal(25 << 20), None);
        assert_eq!(
            s.upload_refusal((25 << 20) + 1).as_deref(),
            Some("Files on this server may be at most 25 MB")
        );
    }

    #[test]
    fn ready_fills_the_store() {
        let s = store();
        assert_eq!(s.me_id(), Some(Id(1)));
        assert_eq!(s.space_of(Id(11)), Some(Id(10)));
        assert_eq!(s.channel(Id(11)).unwrap().name.as_deref(), Some("general"));
        assert_eq!(s.status(Id(2)), Status::Online);
        assert_eq!(s.status(Id(3)), Status::Offline);
        assert!(
            s.permissions(Id(10), Some(Id(11)))
                .contains(Permissions::SEND_MESSAGES)
        );
        assert!(
            !s.permissions(Id(10), None)
                .contains(Permissions::MANAGE_SPACE)
        );
    }

    /// Space 10 owned by me, with roles Mod (21) and Guest (20), `#staff` (12) only Mod sees,
    /// and Carol (3), a Mod; space 40 is another of mine.
    fn view_as_store() -> InstanceStore {
        let mut ready = ready();
        let space = &mut ready.spaces[0];
        space.space.owner_id = Id(1);
        let role = |id: u64, name: &str, position: i32| Role {
            id: Id(id),
            space_id: Id(10),
            name: name.into(),
            color: None,
            hoist: false,
            mentionable: false,
            position,
            permissions: Permissions::empty(),
        };
        space.roles.push(role(20, "Guest", 1));
        space.roles.push(role(21, "Mod", 2));
        let mut staff = channel(12, Some(10), ChannelKind::Text, "staff");
        staff.overrides = vec![
            hermes_proto::models::Override {
                role_id: Id(10),
                allow: Permissions::empty(),
                deny: Permissions::VIEW_CHANNEL,
            },
            hermes_proto::models::Override {
                role_id: Id(21),
                allow: Permissions::VIEW_CHANNEL,
                deny: Permissions::empty(),
            },
        ];
        space.channels.push(staff);
        space.members = vec![
            Member {
                space_id: Id(10),
                user: user(1, "me"),
                nickname: None,
                role_ids: vec![],
                joined_at: 0,
                timeout_until: None,
            },
            Member {
                space_id: Id(10),
                user: user(3, "carol"),
                nickname: None,
                role_ids: vec![Id(21)],
                joined_at: 0,
                timeout_until: None,
            },
        ];
        let mut other = ready.spaces[0].clone();
        other.space.id = Id(40);
        other.roles[0].id = Id(40);
        other.roles[0].space_id = Id(40);
        other.roles.truncate(1);
        other.channels = vec![channel(41, Some(40), ChannelKind::Text, "lobby")];
        ready.spaces.push(other);
        let mut s = InstanceStore::default();
        s.apply_ready(ready);
        s
    }

    fn tree(s: &InstanceStore, space: u64) -> Vec<String> {
        crate::view::channel_tree(s, Id(space))
            .into_iter()
            .map(|c| c.name)
            .collect()
    }

    /// #96: a role preview hides what the role cannot see and changes nothing elsewhere.
    #[test]
    fn viewing_as_a_role_shows_what_it_sees() {
        let mut s = view_as_store();
        assert_eq!(tree(&s, 10), ["general", "staff"]);
        assert!(s.set_view_as(Id(10), Some(ViewAs::Roles(vec![Id(20)]))));
        assert_eq!(tree(&s, 10), ["general"]);
        assert!(
            !s.permissions(Id(10), None)
                .contains(Permissions::MANAGE_SPACE)
        );
        assert_eq!(
            crate::view::previewing(&s, Id(10)).as_deref(),
            Some("Guest")
        );
        // My own permissions and other spaces are as before.
        assert!(
            s.own_permissions(Id(10), None)
                .contains(Permissions::MANAGE_SPACE)
        );
        assert_eq!(tree(&s, 40), ["lobby"]);
        assert!(
            s.permissions(Id(40), None)
                .contains(Permissions::MANAGE_SPACE)
        );

        s.set_view_as(Id(10), Some(ViewAs::Roles(vec![Id(20), Id(21)])));
        assert_eq!(tree(&s, 10), ["general", "staff"]);
        assert_eq!(
            crate::view::previewing(&s, Id(10)).as_deref(),
            Some("Guest + Mod")
        );

        assert!(s.set_view_as(Id(10), None));
        assert_eq!(s.view_as(Id(10)), None);
        assert!(
            s.permissions(Id(10), None)
                .contains(Permissions::MANAGE_SPACE)
        );
    }

    #[test]
    fn viewing_as_a_member_uses_their_roles() {
        let mut s = view_as_store();
        assert!(s.set_view_as(Id(10), Some(ViewAs::Member(Id(3)))));
        assert_eq!(tree(&s, 10), ["general", "staff"]);
        assert_eq!(
            crate::view::previewing(&s, Id(10)).as_deref(),
            Some("carol")
        );
        assert!(!crate::view::outranks(&s, Id(10), Id(1)), "never above me");
        // Their leaving ends it.
        s.apply(
            ServerEvent::MemberRemove {
                space_id: Id(10),
                user_id: Id(3),
            },
            0,
        );
        assert_eq!(s.view_as(Id(10)), None);
    }

    #[test]
    fn previews_end_when_they_stop_making_sense() {
        let mut s = view_as_store();
        s.set_view_as(Id(10), Some(ViewAs::Roles(vec![Id(21)])));
        s.apply(
            ServerEvent::RoleDelete {
                id: Id(21),
                space_id: Id(10),
            },
            0,
        );
        // Mod went: what is left is @everyone.
        assert_eq!(s.view_as(Id(10)), Some(&ViewAs::Roles(vec![])));
        assert_eq!(
            crate::view::previewing(&s, Id(10)).as_deref(),
            Some("@everyone")
        );
        // A reconnect keeps it.
        s.apply_ready(ready());
        assert_eq!(
            s.view_as(Id(10)),
            None,
            "space 10 is no longer mine in this ready"
        );
        // Someone without Manage Roles cannot start one.
        assert!(!s.set_view_as(Id(10), Some(ViewAs::Roles(vec![]))));
        let mut s = view_as_store();
        s.set_view_as(Id(40), Some(ViewAs::Roles(vec![])));
        s.apply(ServerEvent::SpaceDelete { id: Id(40) }, 0);
        assert_eq!(s.view_as(Id(40)), None);
    }

    /// What the views redraw for: a new message is not a change of its channel, an echo of what
    /// is known is none at all, and my own message is read however it arrives.
    #[test]
    fn only_news_is_a_change() {
        let mut s = store();
        live_window(&mut s, 11);
        let bob = user(2, "bob");
        s.learn_author(&message(99, 11, &bob, ""));
        let hello = ServerEvent::MessageCreate(message(100, 11, &bob, "hello"));
        assert_eq!(
            s.apply(hello, 0),
            [Changed::Messages(Id(11)), Changed::LastMessage(Id(11))]
        );
        let mut renamed = bob.clone();
        renamed.display_name = Some("Bobby".into());
        let again = ServerEvent::MessageCreate(message(101, 11, &renamed, "it's me"));
        assert!(s.apply(again, 0).contains(&Changed::Users));
        assert!(s.unread(Id(11)));

        let read = ReadState {
            channel_id: Id(11),
            last_read_id: Id(101),
            mention_count: 0,
        };
        let event = ServerEvent::ReadStateUpdate(read);
        assert_eq!(s.apply(event.clone(), 0), [Changed::ReadState(Id(11))]);
        assert_eq!(s.apply(event, 0), []);

        let me = user(1, "alice");
        s.resolve_pending(1, message(102, 11, &me, "hi"));
        assert!(!s.unread(Id(11)));
        assert_eq!(s.read_states[&Id(11)].last_read_id, Id(102));
    }

    /// #86: voice channels are never unread, a channel whose last message went back (a delete)
    /// follows the server, and my own newest message is read.
    #[test]
    fn unread_only_for_messages_i_can_read() {
        let mut s = store();
        let bob = user(2, "bob");
        let mut voice = channel(12, Some(10), ChannelKind::Voice, "lounge");
        voice.last_message_id = Some(Id(90));
        s.apply(ServerEvent::ChannelCreate(voice), 0);
        s.apply(
            ServerEvent::ReadStateUpdate(ReadState {
                channel_id: Id(12),
                last_read_id: Id(0),
                mention_count: 3,
            }),
            0,
        );
        assert!(!s.unread(Id(12)));
        assert_eq!(s.mention_count(Id(12)), 0);

        // Bob posts and deletes: the server moves the last message back to what I read.
        s.apply(ServerEvent::MessageCreate(message(100, 11, &bob, "hi")), 0);
        s.apply(
            ServerEvent::ReadStateUpdate(ReadState {
                channel_id: Id(11),
                last_read_id: Id(100),
                mention_count: 0,
            }),
            0,
        );
        s.apply(
            ServerEvent::MessageCreate(message(101, 11, &bob, "oops")),
            0,
        );
        assert!(s.unread(Id(11)));
        let mut general = s.channel(Id(11)).unwrap().clone();
        general.last_message_id = Some(Id(100));
        s.apply(ServerEvent::ChannelUpdate(general), 0);
        assert!(!s.unread(Id(11)));

        // My own newest message never makes the channel unread, even behind an old read mark.
        live_window(&mut s, 11);
        let me = user(1, "me");
        s.apply(ServerEvent::MessageCreate(message(102, 11, &me, "mine")), 0);
        s.apply(
            ServerEvent::ReadStateUpdate(ReadState {
                channel_id: Id(11),
                last_read_id: Id(100),
                mention_count: 0,
            }),
            0,
        );
        assert!(!s.unread(Id(11)));
    }

    /// The ghost dot: the server's last message is one the open channel never shows (here the
    /// window is empty). Reading the channel still clears it.
    #[test]
    fn an_open_channel_is_read_up_to_its_last_message() {
        let mut s = store();
        let bob = user(2, "bob");
        let mut general = s.channel(Id(11)).unwrap().clone();
        general.last_message_id = Some(Id(100));
        s.apply(ServerEvent::ChannelUpdate(general), 0);
        assert!(s.unread(Id(11)));
        // Not loaded yet: nothing to mark.
        assert_eq!(s.read_up_to(Id(11)), None);
        live_window(&mut s, 11);
        assert_eq!(s.read_up_to(Id(11)), Some(Id(100)));

        // A newer message loaded wins over the channel's last one, and once read nothing is left.
        s.apply(ServerEvent::MessageCreate(message(101, 11, &bob, "hi")), 0);
        assert_eq!(s.read_up_to(Id(11)), Some(Id(101)));
        s.apply(
            ServerEvent::ReadStateUpdate(ReadState {
                channel_id: Id(11),
                last_read_id: Id(101),
                mention_count: 0,
            }),
            0,
        );
        assert_eq!(s.read_up_to(Id(11)), None);
        assert!(!s.unread(Id(11)));
    }

    #[test]
    fn messages_are_appended_only_to_live_windows() {
        let mut s = store();
        let bob = user(2, "bob");
        s.apply(ServerEvent::MessageCreate(message(100, 11, &bob, "hi")), 0);
        assert!(s.window(Id(11)).is_none(), "no window opened yet");
        assert_eq!(s.channel(Id(11)).unwrap().last_message_id, Some(Id(100)));
        assert!(s.unread(Id(11)));

        live_window(&mut s, 11);
        s.apply(
            ServerEvent::MessageCreate(message(101, 11, &bob, "again")),
            0,
        );
        let ids: Vec<u64> = s
            .window(Id(11))
            .unwrap()
            .messages
            .iter()
            .map(|m| m.id.0)
            .collect();
        assert_eq!(ids, [101]);
        // Duplicate delivery is ignored.
        s.apply(
            ServerEvent::MessageCreate(message(101, 11, &bob, "again")),
            0,
        );
        assert_eq!(s.window(Id(11)).unwrap().messages.len(), 1);
    }

    #[test]
    fn pending_messages_are_replaced_by_nonce_or_response() {
        let mut s = store();
        live_window(&mut s, 11);
        let me = user(1, "me");
        for (local_id, nonce) in [(1, "n1"), (2, "n2")] {
            s.add_pending(PendingMessage {
                local_id,
                nonce: nonce.into(),
                channel_id: Id(11),
                content: "x".into(),
                reply_to: None,
                attachments: vec![],
                poll: None,
                state: PendingState::Sending,
                created_at: 0,
            });
        }
        // Gateway first, then the REST response.
        let mut m = message(200, 11, &me, "x");
        m.nonce = Some("n1".into());
        s.apply(ServerEvent::MessageCreate(m.clone()), 0);
        assert_eq!(s.window(Id(11)).unwrap().pending.len(), 1);
        s.resolve_pending(1, m);
        // REST first, then the gateway.
        let mut m2 = message(201, 11, &me, "x");
        s.resolve_pending(2, m2.clone());
        m2.nonce = Some("n2".into());
        s.apply(ServerEvent::MessageCreate(m2), 0);

        let w = s.window(Id(11)).unwrap();
        assert!(w.pending.is_empty());
        let ids: Vec<u64> = w.messages.iter().map(|m| m.id.0).collect();
        assert_eq!(ids, [200, 201]);
        assert!(!s.unread(Id(11)), "own messages mark the channel read");
    }

    #[test]
    fn live_messages_survive_a_slower_first_page() {
        let mut s = store();
        let bob = user(2, "bob");
        let me = user(1, "me");
        // The window exists (a pending message) but its first page has not arrived yet.
        s.add_pending(PendingMessage {
            local_id: 1,
            nonce: "n1".into(),
            channel_id: Id(11),
            content: "mine".into(),
            reply_to: None,
            attachments: vec![],
            poll: None,
            state: PendingState::Sending,
            created_at: 0,
        });
        let mut mine = message(30, 11, &me, "mine");
        mine.nonce = Some("n1".into());
        s.apply(ServerEvent::MessageCreate(mine), 0);
        // The page was read before message 30 existed.
        s.merge_history(
            Id(11),
            HistoryAnchor::Latest,
            vec![message(10, 11, &bob, "a"), message(20, 11, &bob, "b")],
            PAGE,
        );
        let w = s.window(Id(11)).unwrap();
        let ids: Vec<u64> = w.messages.iter().map(|m| m.id.0).collect();
        assert_eq!(ids, [10, 20, 30]);
        assert!(w.pending.is_empty());
    }

    #[test]
    fn edits_deletes_and_reactions() {
        let mut s = store();
        let bob = user(2, "bob");
        let mut m = message(100, 11, &bob, "hi");
        s.merge_history(Id(11), HistoryAnchor::Latest, vec![m.clone()], PAGE);

        let r = |user: u64| ReactionEvent {
            message_id: Id(100),
            channel_id: Id(11),
            emoji: "😀".into(),
            user_id: Id(user),
        };
        s.apply(ServerEvent::ReactionAdd(r(2)), 0);
        s.apply(ServerEvent::ReactionAdd(r(1)), 0);
        let get = |s: &InstanceStore| s.window(Id(11)).unwrap().get(Id(100)).unwrap().clone();
        assert_eq!(
            get(&s).reactions,
            [ReactionSummary {
                emoji: "😀".into(),
                count: 2,
                me: true
            }]
        );

        // A broadcast edit says `me: false`; ours stays.
        m.content = "edited".into();
        m.reactions = vec![ReactionSummary {
            emoji: "😀".into(),
            count: 2,
            me: false,
        }];
        s.apply(ServerEvent::MessageUpdate(m), 0);
        assert_eq!(get(&s).content, "edited");
        assert!(get(&s).reactions[0].me);

        // Votes: what I chose stays when others vote or the message changes.
        let mut m = get(&s).clone();
        m.poll = Some(hermes_proto::models::Poll {
            options: vec!["Soup".into(), "Stew".into()],
            votes: vec![0, 0],
            ..Default::default()
        });
        s.apply(ServerEvent::MessageUpdate(m.clone()), 0);
        let update = |votes: [u32; 2], voters, mine| {
            ServerEvent::PollUpdate(PollUpdate {
                message_id: Id(100),
                channel_id: Id(11),
                votes: votes.to_vec(),
                voters,
                closes_at: None,
                mine,
            })
        };
        s.apply(update([0, 1], 1, Some(vec![1])), 0);
        s.apply(update([1, 1], 2, None), 0);
        s.apply(ServerEvent::MessageUpdate(m), 0);
        let poll = get(&s).poll.clone().unwrap();
        assert_eq!(poll.mine, [1]);
        assert_eq!(poll.options[1], "Stew");

        s.apply(ServerEvent::ReactionRemove(r(1)), 0);
        s.apply(ServerEvent::ReactionRemove(r(2)), 0);
        assert!(get(&s).reactions.is_empty());

        s.apply(
            ServerEvent::MessageDelete {
                id: Id(100),
                channel_id: Id(11),
            },
            0,
        );
        assert!(get(&s).deleted);
        assert!(get(&s).content.is_empty());
    }

    #[test]
    fn mentions_raise_the_count_until_read() {
        let mut s = store();
        let bob = user(2, "bob");
        let mut m = message(100, 11, &bob, "<@1>");
        m.mentions.users = vec![Id(1)];
        s.apply(ServerEvent::MessageCreate(m), 0);
        assert_eq!(s.mention_count(Id(11)), 1);
        s.apply(
            ServerEvent::ReadStateUpdate(ReadState {
                channel_id: Id(11),
                last_read_id: Id(100),
                mention_count: 0,
            }),
            0,
        );
        assert_eq!(s.mention_count(Id(11)), 0);
        assert!(!s.unread(Id(11)));
    }

    #[test]
    fn merged_read_marks_keep_the_newer() {
        let mut s = store();
        let bob = user(2, "bob");
        let mut m = message(100, 11, &bob, "<@1>");
        m.mentions.users = vec![Id(1)];
        s.apply(ServerEvent::MessageCreate(m), 0);
        assert!(s.unread(Id(11)));
        // A mark before the mention keeps it counted; one at the end reads the channel.
        s.merge_read_marks(&[(Id(11), Id(50))]);
        assert_eq!(s.read_states[&Id(11)].last_read_id, Id(50));
        assert_eq!(s.mention_count(Id(11)), 1);
        assert!(s.unread(Id(11)));
        s.merge_read_marks(&[(Id(11), Id(100))]);
        assert!(!s.unread(Id(11)));
        assert_eq!(s.mention_count(Id(11)), 0);
        s.merge_read_marks(&[(Id(11), Id(60))]);
        assert_eq!(s.read_states[&Id(11)].last_read_id, Id(100));
    }

    #[test]
    fn typing_expires_and_stops_on_message() {
        let mut s = store();
        let typing = |user| ServerEvent::TypingStart {
            channel_id: Id(11),
            user_id: Id(user),
            timestamp: 0,
        };
        s.apply(typing(2), 1000);
        s.apply(typing(1), 1000); // me: ignored
        assert_eq!(s.typing(Id(11), 1000), [Id(2)]);
        assert_eq!(s.expire_typing(1000 + TYPING_MS), [Id(11)]);
        assert!(s.typing(Id(11), 1000).is_empty());

        s.apply(typing(2), 0);
        s.apply(
            ServerEvent::MessageCreate(message(5, 11, &user(2, "bob"), "x")),
            0,
        );
        assert!(s.typing(Id(11), 0).is_empty());
    }

    #[test]
    fn history_windows_merge_and_cap() {
        let mut s = store();
        let bob = user(2, "bob");
        let page = |from: u64, n: u64| -> Vec<Message> {
            (from..from + n)
                .map(|i| message(i, 11, &bob, "m"))
                .collect()
        };
        s.apply(ServerEvent::MessageCreate(message(1000, 11, &bob, "x")), 0);
        s.merge_history(Id(11), HistoryAnchor::Latest, page(951, 50), PAGE);
        let w = s.window(Id(11)).unwrap();
        assert!(w.reached_end && !w.reached_start);

        for i in 0..10 {
            let first = 951 - 50 * (i + 1);
            s.merge_history(
                Id(11),
                HistoryAnchor::Before(Id(first + 50)),
                page(first, 50),
                PAGE,
            );
        }
        let w = s.window(Id(11)).unwrap();
        assert_eq!(w.messages.len(), WINDOW_MAX);
        assert!(!w.reached_end, "capped at the newest end");
        assert_eq!(w.messages[0].id, Id(451));

        s.merge_history(Id(11), HistoryAnchor::Before(Id(451)), page(440, 11), PAGE);
        assert!(s.window(Id(11)).unwrap().reached_start);

        s.merge_history(Id(11), HistoryAnchor::Around(Id(990)), page(965, 36), PAGE);
        let w = s.window(Id(11)).unwrap();
        assert!(w.reached_end, "ends at the newest message");
    }

    #[test]
    fn idle_windows_are_trimmed() {
        let mut s = store();
        let bob = user(2, "bob");
        let msgs: Vec<Message> = (1..=120).map(|i| message(i, 11, &bob, "m")).collect();
        s.merge_history(Id(11), HistoryAnchor::Latest, msgs, 200);
        s.window_mut(Id(11)).last_viewed = 0;
        assert!(s.trim_windows(IDLE_WINDOW_MS - 1, &[]).is_empty());
        assert!(s.trim_windows(IDLE_WINDOW_MS, &[Id(11)]).is_empty(), "kept");
        assert_eq!(s.trim_windows(IDLE_WINDOW_MS, &[]), [Id(11)]);
        let w = s.window(Id(11)).unwrap();
        assert_eq!(w.messages.len(), PAGE as usize);
        assert_eq!(w.messages.last().unwrap().id, Id(120));
    }

    #[test]
    fn space_lifecycle_and_members() {
        let mut s = store();
        let bob = user(2, "bob");
        assert!(s.set_members(
            Id(10),
            vec![Member {
                space_id: Id(10),
                user: bob.clone(),
                nickname: Some("Bobby".into()),
                role_ids: vec![],
                joined_at: 0,
                timeout_until: None,
            }]
        ));
        assert_eq!(s.display_name(Some(Id(10)), Id(2)), "Bobby");
        assert_eq!(s.display_name(None, Id(2)), "bob");

        let mut renamed = bob.clone();
        renamed.display_name = Some("Robert".into());
        s.apply(ServerEvent::UserUpdate(renamed), 0);
        assert_eq!(s.member(Id(10), Id(2)).unwrap().user.name(), "Robert");

        s.apply(
            ServerEvent::ChannelCreate(channel(12, Some(10), ChannelKind::Voice, "Lounge")),
            0,
        );
        assert_eq!(s.space_of(Id(12)), Some(Id(10)));
        s.apply(
            ServerEvent::ChannelDelete {
                id: Id(12),
                space_id: Id(10),
            },
            0,
        );
        assert!(s.channel(Id(12)).is_none());

        s.apply(ServerEvent::SpaceDelete { id: Id(10) }, 0);
        assert!(s.spaces.is_empty());
        assert!(s.channel(Id(11)).is_none());
    }

    #[test]
    fn a_new_ready_keeps_pending_messages_only() {
        let mut s = store();
        live_window(&mut s, 11);
        s.add_pending(PendingMessage {
            local_id: 1,
            nonce: "n".into(),
            channel_id: Id(11),
            content: "queued".into(),
            reply_to: None,
            attachments: vec![],
            poll: None,
            state: PendingState::Queued,
            created_at: 0,
        });
        s.apply_ready(ready());
        let w = s.window(Id(11)).unwrap();
        assert!(!w.loaded);
        assert_eq!(w.pending.len(), 1);
    }

    #[test]
    fn a_thread_goes_by_its_channel_and_never_moves() {
        let mut s = store();
        let mut thread = Thread {
            channel: channel(500, Some(10), ChannelKind::Thread, ""),
            messages: 1,
        };
        thread.channel.parent_id = Some(Id(11));
        thread.channel.last_message_id = Some(Id(501));
        s.apply(ServerEvent::ThreadUpdate(thread.clone()), 0);
        assert_eq!(s.ruling_channel(Id(500)), Id(11));
        assert_eq!(
            s.own_permissions(Id(10), Some(Id(500))),
            s.own_permissions(Id(10), Some(Id(11)))
        );
        assert!(!s.unread(Id(500)), "not one I follow");
        let mark = ReadState {
            channel_id: Id(500),
            last_read_id: Id(500),
            mention_count: 0,
        };
        s.apply(ServerEvent::ReadStateUpdate(mark), 0);
        assert!(s.unread(Id(500)));

        // What I write there is sealed for channel 11: the server can't move it elsewhere, or
        // make a thread of a channel.
        s.apply(
            ServerEvent::ChannelCreate(channel(12, Some(10), ChannelKind::Text, "open")),
            0,
        );
        let mut moved = thread.clone();
        moved.channel.parent_id = Some(Id(12));
        s.apply(ServerEvent::ThreadUpdate(moved), 0);
        assert_eq!(s.ruling_channel(Id(500)), Id(11));
        let mut taken = thread;
        taken.channel.id = Id(12);
        s.apply(ServerEvent::ThreadUpdate(taken), 0);
        assert_eq!(s.ruling_channel(Id(12)), Id(12));

        let (id, space_id) = (Id(11), Id(10));
        s.apply(ServerEvent::ChannelDelete { id, space_id }, 0);
        assert!(s.channel(Id(500)).is_none());
    }
}
