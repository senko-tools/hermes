//! The space settings page (PLAN.md sections 15.1 and 15.4), over the whole window: Overview, Roles,
//! Channels & permissions, Members, Invites, Bans and Audit log. Everything is read from the store;
//! the invite, ban and audit lists are loaded over REST when their tab opens. Changes go through
//! REST and come back as gateway events, so the store stays the only source of truth.

use crate::ui::ButtonKind;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, FontWeight, SharedString, Subscription, Window, div};
use hermes_client_core::proto::api::{
    CreateRoleRequest, OverrideRequest, RolePosition, UpdateMemberRequest, UpdateRoleRequest,
    UpdateSpaceRequest, VoiceStatePatchRequest,
};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::{
    AuditAction, AuditEntry, Ban, ChannelKind, Invite, Member, Override, Role,
};
use hermes_client_core::proto::permissions::{CATALOG, PermissionGroup, Permissions};
use hermes_client_core::store::{InstanceStore, ViewAs};
use hermes_client_core::{CoreError, InstanceId, now_ms, time, view};

use crate::assets::{self, icon};
use crate::drag::{Ghost, Item, Kind, Shape};
use crate::menu_entries::{Action, Target};
use crate::results::Remote;
use crate::settings::{
    DeviceChoice, centered, frame, group, group_card, muted, page_body, page_body_with, page_part,
    setting_below, setting_fit, setting_pair,
};
use crate::shell::Shell;
use crate::theme::{self, px};

mod channels;
mod lists;
mod members;
mod overview;
mod roles;

const AUDIT_PAGE: u32 = 50;
/// How many members the list shows at first, and how many more each "Show more" adds.
const MEMBER_PAGE: usize = 50;
/// Preset colors offered next to the hex field.
const SWATCHES: [u32; 12] = [
    0x1ABC9C, 0x2ECC71, 0x3498DB, 0x9B59B6, 0xE91E63, 0xF1C40F, 0xE67E22, 0xE74C3C, 0x95A5A6,
    0x607D8B, 0x11806A, 0x206694,
];

/// The page's tabs; which ones I see is `view::space_settings_tabs` (#82).
pub use hermes_client_core::view::SpaceTab as Tab;

fn tab_icon(tab: Tab) -> &'static str {
    match tab {
        Tab::Overview => assets::INFO,
        Tab::Roles => assets::SHIELD,
        Tab::Channels => assets::POUND,
        Tab::Members => assets::USERS,
        Tab::Encryption => assets::LOCK,
        Tab::Invites => assets::LINK,
        Tab::Bans => assets::BAN,
        Tab::Reports => assets::BELL,
        Tab::Audit => assets::FILE,
    }
}

/// One permission in an override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    Deny,
    Inherit,
    Allow,
}

impl Tri {
    pub fn of(ov: Option<&Override>, flag: Permissions) -> Tri {
        match ov {
            Some(o) if o.allow.contains(flag) => Tri::Allow,
            Some(o) if o.deny.contains(flag) => Tri::Deny,
            _ => Tri::Inherit,
        }
    }

    /// `(allow, deny)` with `flag` set to `self`.
    pub fn apply(
        self,
        allow: Permissions,
        deny: Permissions,
        flag: Permissions,
    ) -> (Permissions, Permissions) {
        let (allow, deny) = (allow - flag, deny - flag);
        match self {
            Tri::Allow => (allow | flag, deny),
            Tri::Deny => (allow, deny | flag),
            Tri::Inherit => (allow, deny),
        }
    }
}

/// The bits I may allow or deny in `role`'s override in `channel`, or `None` if I may not change
/// that override at all. As the server checks it: Manage channels and Manage roles in the
/// channel, and the role is `@everyone`, one of mine or below my highest role; an override may
/// only hold bits I have there myself.
pub fn override_access(s: &InstanceStore, space: Id, channel: Id, role: Id) -> Option<Permissions> {
    let have = s.channel_permissions(channel);
    if !have.contains(Permissions::MANAGE_CHANNELS | Permissions::MANAGE_ROLES) {
        return None;
    }
    let st = s.spaces.get(&space)?;
    let role = st.role(role)?;
    let me = st.members.get(&s.me_id()?)?;
    let allowed = role.is_everyone()
        || me.role_ids.contains(&role.id)
        || hermes_client_core::proto::permissions::can_manage_role(&st.space, &st.roles, me, role);
    allowed.then_some(have)
}

/// Whether setting `flag` to `tri` in an override (`ov`, if there is one) is something the server
/// takes, with `access` from [`override_access`]. Emptying the override deletes it, which needs no
/// bits of mine.
pub fn override_change_allowed(
    access: Option<Permissions>,
    ov: Option<&Override>,
    flag: Permissions,
    tri: Tri,
) -> bool {
    access.is_some_and(|have| {
        let (allow, deny) = ov.map_or_else(Default::default, |o| (o.allow, o.deny));
        let (allow, deny) = tri.apply(allow, deny, flag);
        let bits = allow | deny;
        bits.is_empty() || have.contains(bits)
    })
}

/// The role being edited, unsaved.
pub struct RoleDraft {
    pub id: Id,
    name: Entity<InputState>,
    color: Entity<InputState>,
    pub hoist: bool,
    pub mentionable: bool,
    pub permissions: Permissions,
    _inputs: Vec<Subscription>,
}

/// What a space's settings page remembers (one per space, kept while the app runs).
pub struct SpacePage {
    pub inst: InstanceId,
    pub space: Id,
    pub tab: Tab,
    name: Entity<InputState>,
    description: Entity<InputState>,
    member_query: Entity<InputState>,
    /// The overview's fields differ from the store.
    overview_dirty: bool,
    /// The name and description the overview's fields were filled with: a save sends only
    /// what was edited since, so it cannot undo someone else's change to the other field.
    overview_loaded: (String, String),
    pub role: Option<RoleDraft>,
    /// The channel and role whose overrides are shown.
    pub channel: Option<Id>,
    pub override_role: Option<Id>,
    /// The member whose actions are shown.
    pub member: Option<Id>,
    /// How many members the list shows (grows by [`MEMBER_PAGE`]).
    member_limit: usize,
    /// The channel page's role dropdown and its subscription.
    override_select: Option<(Entity<SelectState<Vec<DeviceChoice>>>, Subscription)>,
    pub invites: Remote<Vec<Invite>>,
    pub bans: Remote<Vec<Ban>>,
    pub reports: Remote<Vec<hermes_client_core::proto::models::Report>>,
    pub audit: Remote<Vec<AuditEntry>>,
    /// The audit log has older entries to load.
    pub audit_more: bool,
    /// The Encryption tab.
    pub keys: crate::key_settings::KeySettings,
    _inputs: Vec<Subscription>,
}

/// `0xRRGGBB` as `#RRGGBB`.
pub fn color_hex(color: u32) -> String {
    format!("#{:06X}", color & 0xFF_FFFF)
}

/// `#RRGGBB` or `RRGGBB` (also `#RGB`); `None` if empty, `Err` if malformed.
pub fn parse_color(text: &str) -> Result<Option<u32>, ()> {
    let hex = text.trim().trim_start_matches('#');
    if hex.is_empty() {
        return Ok(None);
    }
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(());
    }
    let hex = match hex.len() {
        3 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 => hex.to_owned(),
        _ => return Err(()),
    };
    u32::from_str_radix(&hex, 16).map(Some).map_err(|_| ())
}

/// The new positions after dropping role `moved` onto `onto` (`roles` highest first): the role
/// takes `onto`'s place. Positions are renumbered from 1 at the bottom; only changes are returned.
/// `@everyone` never moves.
pub fn reorder_roles(roles: &[Role], moved: Id, onto: Id) -> Vec<RolePosition> {
    let mut list: Vec<&Role> = roles.iter().filter(|r| !r.is_everyone()).collect();
    let (Some(from), Some(to)) = (
        list.iter().position(|r| r.id == moved),
        list.iter().position(|r| r.id == onto),
    ) else {
        return Vec::new();
    };
    if from == to {
        return Vec::new();
    }
    let role = list.remove(from);
    list.insert(to, role);
    let n = list.len() as i32;
    list.iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let position = n - i as i32;
            (r.position != position).then_some(RolePosition { id: r.id, position })
        })
        .collect()
}

/// Members matching `query` (name, nickname or username, case-insensitive), by name, with the
/// name they show as. Runs on every frame of the Members tab, so each name is lowercased once.
pub fn filter_members<'s>(
    s: &'s InstanceStore,
    space: Id,
    query: &str,
) -> Vec<(String, &'s Member)> {
    let Some(st) = s.spaces.get(&space) else {
        return Vec::new();
    };
    let q = query.trim().to_lowercase();
    let mut out: Vec<(String, String, &Member)> = st
        .members
        .values()
        .filter_map(|m| {
            let name = s.display_name(Some(space), m.user.id);
            let lower = name.to_lowercase();
            let matches =
                q.is_empty() || lower.contains(&q) || m.user.username.to_lowercase().contains(&q);
            matches.then_some((lower, name, m))
        })
        .collect();
    // Same names keep one order from frame to frame.
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.user.id.cmp(&b.2.user.id)));
    out.into_iter().map(|(_, name, m)| (name, m)).collect()
}

/// A readable line for an audit entry ("Alice kicked Bob") and its details.
pub fn describe(s: &InstanceStore, space: Id, entry: &AuditEntry) -> (String, String) {
    let actor = s.display_name(Some(space), entry.actor_id);
    let detail_name = entry
        .details
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let target = entry.target_id.map(|id| {
        if let Some(role) = s.spaces.get(&space).and_then(|st| st.role(id)) {
            format!("role {}", role.name)
        } else if let Some(c) = s.channel(id) {
            format!("#{}", c.name.clone().unwrap_or_default())
        } else if s.user(id).is_some() || s.member(space, id).is_some() {
            s.display_name(Some(space), id)
        } else {
            detail_name.clone().unwrap_or_else(|| format!("#{id}"))
        }
    });
    let t = target.unwrap_or_default();
    use AuditAction as A;
    let what = match entry.action {
        A::SpaceUpdate => "changed the server settings".to_owned(),
        A::SpaceTransfer => format!("gave the server to {t}"),
        A::MemberUpdate => format!("updated {t}"),
        A::MemberKick => format!("kicked {t}"),
        A::MemberBan => format!("banned {t}"),
        A::MemberUnban => format!("unbanned {t}"),
        A::RoleCreate => format!("created {t}"),
        A::RoleUpdate => format!("changed {t}"),
        A::RoleDelete => format!(
            "deleted role {}",
            detail_name.clone().unwrap_or_else(|| t.clone())
        ),
        A::RolesReorder => "reordered the roles".to_owned(),
        A::ChannelCreate => format!("created {t}"),
        A::ChannelUpdate => format!("changed {t}"),
        A::ChannelDelete => format!(
            "deleted channel {}",
            detail_name.clone().unwrap_or_else(|| t.clone())
        ),
        A::ChannelsReorder => "reordered the channels".to_owned(),
        A::OverrideUpdate => format!("changed the permissions of {t}"),
        A::OverrideDelete => format!("removed a permission override from {t}"),
        A::MessageDelete => "deleted a message".to_owned(),
        A::MemberVoiceUpdate => format!("changed the voice mute / deafen of {t}"),
        A::MemberMove => format!("moved {t} to another voice channel"),
        A::MemberDisconnect => format!("disconnected {t} from voice"),
        A::MemberTimeout => format!("changed the timeout of {t}"),
        A::MessagePin => "pinned a message".to_owned(),
        A::MessageUnpin => "unpinned a message".to_owned(),
        A::InviteCreate => "created an invite".to_owned(),
        A::InviteRevoke => "revoked an invite".to_owned(),
        A::KeyPolicyUpdate => "changed the encryption rules".to_owned(),
        A::MessageDeleteBulk => "deleted several messages".to_owned(),
        A::AttachmentRemove => "removed a file from a message".to_owned(),
        A::Unknown => format!("did something this version of Hermes doesn't know ({t})"),
    };
    let details = match entry.details.as_object() {
        Some(map) if !map.is_empty() => {
            if let Some(reason) = map.get("reason").and_then(|r| r.as_str()) {
                format!("reason: {reason}")
            } else {
                let keys: Vec<&str> = map
                    .keys()
                    .map(String::as_str)
                    .filter(|k| *k != "name")
                    .collect();
                if keys.is_empty() {
                    String::new()
                } else {
                    format!("changed: {}", keys.join(", ").replace('_', " "))
                }
            }
        }
        _ => String::new(),
    };
    (format!("{actor} {what}"), details)
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

impl Shell {
    pub fn open_space_settings(
        &mut self,
        inst: InstanceId,
        space: Id,
        tab: Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = (inst.clone(), space);
        if !self.space_pages.contains_key(&key) {
            let (name, description) = {
                let store = self.core.store();
                store
                    .instance(&inst)
                    .and_then(|s| s.spaces.get(&space))
                    .map(|st| {
                        (
                            st.space.name.clone(),
                            st.space.description.clone().unwrap_or_default(),
                        )
                    })
                    .unwrap_or_default()
            };
            let field = |value: String,
                         placeholder: &'static str,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx).placeholder(placeholder);
                    input.set_value(value, window, cx);
                    input
                })
            };
            let overview_loaded = (name.clone(), description.clone());
            let name = field(name, "Name", window, cx);
            let description = field(description, "What is this server about?", window, cx);
            let member_query = field(String::new(), "Search members", window, cx);
            let page_key = key.clone();
            let notify_key = key.clone();
            let subscribe_overview =
                move |this: &mut Shell,
                      event: &InputEvent,
                      key: &(InstanceId, Id),
                      cx: &mut Context<Shell>| {
                    match event {
                        InputEvent::Change => {
                            if let Some(page) = this.space_pages.get_mut(key) {
                                page.overview_dirty = true;
                            }
                            cx.notify();
                        }
                        InputEvent::PressEnter { .. } => this.save_overview(key.clone(), cx),
                        _ => {}
                    }
                };
            let first_key = page_key.clone();
            let inputs = vec![
                cx.subscribe_in(&name, window, move |this, _, event, _, cx| {
                    subscribe_overview(this, event, &first_key, cx);
                }),
                cx.subscribe_in(&description, window, move |this, _, event, _, cx| {
                    subscribe_overview(this, event, &page_key, cx);
                }),
                cx.subscribe_in(&member_query, window, move |_, _, _: &InputEvent, _, cx| {
                    let _ = &notify_key;
                    cx.notify();
                }),
            ];
            self.space_pages.insert(
                key.clone(),
                SpacePage {
                    inst: inst.clone(),
                    space,
                    tab,
                    name,
                    description,
                    member_query,
                    overview_dirty: false,
                    overview_loaded,
                    role: None,
                    channel: None,
                    override_role: None,
                    member: None,
                    member_limit: MEMBER_PAGE,
                    override_select: None,
                    invites: Remote::Idle,
                    bans: Remote::Idle,
                    reports: Remote::Idle,
                    audit: Remote::Idle,
                    audit_more: false,
                    keys: Default::default(),
                    _inputs: inputs,
                },
            );
        } else if let Some(page) = self.space_pages.get(&key)
            && !page.overview_dirty
        {
            // The page is kept while the app runs: show the name and description as they are
            // now, not as they were when it was first opened.
            let current = {
                let store = self.core.store();
                store
                    .instance(&inst)
                    .and_then(|s| s.spaces.get(&space))
                    .map(|st| {
                        (
                            st.space.name.clone(),
                            st.space.description.clone().unwrap_or_default(),
                        )
                    })
            };
            if let Some((name, description)) = current {
                let (name_input, description_input) = (page.name.clone(), page.description.clone());
                if let Some(page) = self.space_pages.get_mut(&key) {
                    page.overview_loaded = (name.clone(), description.clone());
                }
                // `set_value` sends no `Change`, so the page does not turn dirty.
                name_input.update(cx, |input, cx| input.set_value(name, window, cx));
                description_input.update(cx, |input, cx| input.set_value(description, window, cx));
            }
        }
        self.open_space_page = Some(key);
        self.set_space_tab(tab, false, cx);
        cx.notify();
    }

    /// Closes the page when I can no longer change anything in it (my roles changed while it
    /// was open, #82), and "Server info" when I left the server.
    pub fn check_space_settings(&mut self, cx: &mut Context<Self>) {
        let allowed = |shell: &Self, inst: &InstanceId, space: Id| {
            let store = shell.core.store();
            store
                .instance(inst)
                .is_some_and(|s| view::can_open_space_settings(s, space))
        };
        if let Some((inst, space)) = self.open_space_page.clone()
            && !allowed(self, &inst, space)
        {
            self.close_space_settings(cx);
        }
        if let Some((inst, space)) = self.space_info.clone() {
            let gone = {
                let store = self.core.store();
                store
                    .instance(&inst)
                    .is_none_or(|s| !s.spaces.contains_key(&space))
            };
            if gone {
                self.space_info = None;
                cx.notify();
            }
        }
    }

    pub fn close_space_settings(&mut self, cx: &mut Context<Self>) {
        self.open_space_page = None;
        cx.notify();
    }

    /// Refuses a change while the open server is previewed as someone else (#96).
    fn settings_refused(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((inst, space)) = self.open_space_page.clone() else {
            return false;
        };
        self.refused_while_previewing(&inst, space, cx)
    }

    fn open_page(&mut self) -> Option<&mut SpacePage> {
        let key = self.open_space_page.clone()?;
        self.space_pages.get_mut(&key)
    }

    /// Shows `tab` and loads its REST list (unless already loaded and not `force`).
    fn set_space_tab(&mut self, tab: Tab, force: bool, cx: &mut Context<Self>) {
        let Some(done) = self.open_space_page.clone() else {
            return;
        };
        let (inst, space) = done.clone();
        let manage_invites = {
            let store = self.core.store();
            store
                .instance(&inst)
                .is_some_and(|s| view::can_in_space(s, space, Permissions::MANAGE_INVITES))
        };
        let core = self.core.clone();
        let Some(page) = self.space_pages.get_mut(&done) else {
            return;
        };
        if !force {
            // Its list, not the page of what was open in it last time.
            page.role = None;
            page.channel = None;
            page.member = None;
            page.member_limit = MEMBER_PAGE;
        }
        page.tab = tab;
        crate::settings::reset_page_scroll();
        match tab {
            Tab::Encryption => self.load_key_settings(done, cx),
            Tab::Invites => {
                if !manage_invites
                    || (!force && matches!(page.invites, Remote::Ready(_) | Remote::Loading))
                {
                    return;
                }
                page.invites = Remote::Loading;
                self.run(
                    cx,
                    async move {
                        let rest = core.rest(&inst)?;
                        rest.invites(space).await.map_err(|e| e.to_string())
                    },
                    move |this, result, _, _| {
                        if let Some(page) = this.space_pages.get_mut(&done) {
                            page.invites = match result {
                                Ok(list) => Remote::Ready(list),
                                Err(err) => Remote::Failed(err),
                            };
                        }
                    },
                );
            }
            Tab::Bans => {
                if !force && matches!(page.bans, Remote::Ready(_) | Remote::Loading) {
                    return;
                }
                page.bans = Remote::Loading;
                self.run(
                    cx,
                    async move {
                        let rest = core.rest(&inst)?;
                        rest.bans(space).await.map_err(|e| e.to_string())
                    },
                    move |this, result, _, _| {
                        if let Some(page) = this.space_pages.get_mut(&done) {
                            page.bans = match result {
                                Ok(list) => Remote::Ready(list),
                                Err(err) => Remote::Failed(err),
                            };
                        }
                    },
                );
            }
            Tab::Reports => {
                if !force && matches!(page.reports, Remote::Ready(_) | Remote::Loading) {
                    return;
                }
                page.reports = Remote::Loading;
                self.run(
                    cx,
                    async move {
                        let rest = core.rest(&inst)?;
                        rest.reports(space).await.map_err(|e| e.to_string())
                    },
                    move |this, result, _, _| {
                        if let Some(page) = this.space_pages.get_mut(&done) {
                            page.reports = match result {
                                Ok(list) => Remote::Ready(list),
                                Err(err) => Remote::Failed(err),
                            };
                        }
                    },
                );
            }
            Tab::Audit => {
                if !force && matches!(page.audit, Remote::Ready(_) | Remote::Loading) {
                    return;
                }
                page.audit = Remote::Loading;
                self.load_audit(None, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn load_audit(&mut self, before: Option<Id>, cx: &mut Context<Self>) {
        let Some(key) = self.open_space_page.clone() else {
            return;
        };
        let append = before.is_some();
        if append {
            // Hides "Load older entries" until this page is in, so it is not loaded twice.
            match self.space_pages.get_mut(&key) {
                Some(page) if page.audit_more => page.audit_more = false,
                _ => return,
            }
        }
        let core = self.core.clone();
        let (inst, space) = key.clone();
        self.run(
            cx,
            async move {
                let rest = core.rest(&inst)?;
                rest.audit_log(space, before, AUDIT_PAGE)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |this, result, _, cx| {
                let Some(page) = this.space_pages.get_mut(&key) else {
                    return;
                };
                // An older page belongs to the list whose last entry it was asked after; a
                // reload since then replaced that list.
                let same_list =
                    !append || page.audit.ready().and_then(|l| l.last()).map(|e| e.id) == before;
                if !same_list {
                    return;
                }
                match (result, append) {
                    (Ok(list), _) => {
                        page.audit_more = list.len() as u32 >= AUDIT_PAGE;
                        match (&mut page.audit, append) {
                            (Remote::Ready(old), true) => old.extend(list),
                            _ => page.audit = Remote::Ready(list),
                        }
                    }
                    // The entries already shown stay; the button comes back to try again.
                    (Err(err), true) => {
                        page.audit_more = true;
                        this.error(format!("could not load older entries: {err}"), cx);
                    }
                    (Err(err), false) => page.audit = Remote::Failed(err),
                }
            },
        );
    }

    /// An invite was made from the form: the list shows it.
    pub fn invite_created(&mut self, inst: InstanceId, space: Id, cx: &mut Context<Self>) {
        if self.open_space_page == Some((inst, space)) {
            self.set_space_tab(Tab::Invites, true, cx);
        }
    }

    fn save_overview(&mut self, key: (InstanceId, Id), cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some(page) = self.space_pages.get(&key) else {
            return;
        };
        let name = page.name.read(cx).value().trim().to_owned();
        let description = page.description.read(cx).value().trim().to_owned();
        // Only the fields edited since they were filled in, so saving one does not undo
        // someone else's change to the other.
        let (loaded_name, loaded_description) = &page.overview_loaded;
        let req = UpdateSpaceRequest {
            name: (name != loaded_name.trim()).then(|| name.clone()),
            description: (description != loaded_description.trim())
                .then(|| (!description.is_empty()).then(|| description.clone())),
            icon_id: None,
        };
        let core = self.core.clone();
        let (inst, space) = key.clone();
        self.run(
            cx,
            async move {
                core.rest(&inst)?.update_space(space, &req).await?;
                Ok::<_, CoreError>(())
            },
            move |this, result, _, cx| match result {
                Ok(()) => {
                    if let Some(page) = this.space_pages.get_mut(&key) {
                        page.overview_dirty = false;
                        page.overview_loaded = (name, description);
                    }
                    this.success("Server saved", cx);
                }
                Err(err) => this.error(format!("could not save: {err}"), cx),
            },
        );
    }

    fn pick_space_icon(&mut self, inst: InstanceId, space: Id, cx: &mut Context<Self>) {
        self.pick_picture(crate::crop::CropFor::SpaceIcon(inst, space), cx);
    }

    // ---- roles --------------------------------------------------------------------------------

    /// Starts editing `role` from the store.
    pub fn select_role(&mut self, role: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let found = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space)?.role(role).cloned())
        };
        let Some(found) = found else {
            return;
        };
        let field = |value: String,
                     placeholder: &'static str,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(placeholder);
                input.set_value(value, window, cx);
                input
            })
        };
        let name = field(found.name.clone(), "Role name", window, cx);
        let color = field(
            found.color.map(color_hex).unwrap_or_default(),
            "#RRGGBB or empty",
            window,
            cx,
        );
        let events = vec![
            cx.subscribe_in(&name, window, |this, _, event, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.save_role(cx),
                _ => {}
            }),
            cx.subscribe_in(&color, window, |_, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        if let Some(page) = self.open_page() {
            page.role = Some(RoleDraft {
                id: found.id,
                name,
                color,
                hoist: found.hoist,
                mentionable: found.mentionable,
                permissions: found.permissions,
                _inputs: events,
            });
        }
        cx.notify();
    }

    fn create_role(&mut self, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                let req = CreateRoleRequest {
                    name: "new role".into(),
                    color: None,
                    hoist: None,
                    mentionable: None,
                    permissions: None,
                };
                let role = core.rest(&inst)?.create_role(space, &req).await?;
                Ok::<_, CoreError>(role.id)
            },
            |this, result, window, cx| match result {
                Ok(role) => {
                    this.select_role(role, window, cx);
                    this.info("Role created: give it a name and permissions", cx);
                }
                Err(err) => this.error(format!("could not create the role: {err}"), cx),
            },
        );
    }

    /// The PATCH for what changed against the stored role; `Err` if the color does not parse.
    fn role_changes(
        &self,
        draft: &RoleDraft,
        role: &Role,
        cx: &Context<Self>,
    ) -> Result<UpdateRoleRequest, ()> {
        let color = parse_color(&draft.color.read(cx).value())?;
        let name = draft.name.read(cx).value().trim().to_owned();
        Ok(UpdateRoleRequest {
            name: (name != role.name && !role.is_everyone()).then_some(name),
            color: (color != role.color).then_some(color),
            hoist: (draft.hoist != role.hoist).then_some(draft.hoist),
            mentionable: (draft.mentionable != role.mentionable).then_some(draft.mentionable),
            permissions: (draft.permissions != role.permissions).then_some(draft.permissions),
        })
    }

    fn save_role(&mut self, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some(key) = self.open_space_page.clone() else {
            return;
        };
        let (inst, space) = key.clone();
        let Some(draft) = self.space_pages.get(&key).and_then(|p| p.role.as_ref()) else {
            return;
        };
        let id = draft.id;
        let role = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space)?.role(id).cloned())
        };
        let Some(req) = role.and_then(|r| self.role_changes(draft, &r, cx).ok()) else {
            self.error("the color must be six hex digits, like #3498DB", cx);
            return;
        };
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                let role = core.rest(&inst)?.update_role(space, id, &req).await?;
                Ok::<_, CoreError>(role.name)
            },
            |this, result, _, cx| match result {
                Ok(name) => this.success(format!("Role {name} saved"), cx),
                Err(err) => this.error(format!("could not save the role: {err}"), cx),
            },
        );
    }

    fn move_role(&mut self, role: Id, delta: isize, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let moves = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space))
                .map(|st| {
                    let list: Vec<_> = st.roles.iter().filter(|r| !r.is_everyone()).collect();
                    let i = list.iter().position(|r| r.id == role);
                    let j = i.and_then(|i| i.checked_add_signed(delta));
                    match (i, j.and_then(|j| list.get(j))) {
                        (Some(_), Some(onto)) => reorder_roles(&st.roles, role, onto.id),
                        _ => Vec::new(),
                    }
                })
                .unwrap_or_default()
        };
        self.send_role_order(&inst, space, moves, cx);
    }

    fn send_role_order(
        &self,
        inst: &InstanceId,
        space: Id,
        moves: Vec<RolePosition>,
        cx: &mut Context<Self>,
    ) {
        // Its callers refuse while previewing (`settings_refused`).
        if moves.is_empty() {
            return;
        }
        self.call_status(
            inst,
            "Roles reordered",
            move |r| async move { r.reorder_roles(space, &moves).await },
            cx,
        );
    }

    /// A role was dropped on another.
    pub fn drop_role(&mut self, dragged: Item, target: Item, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let moves = {
            let store = self.core.store();
            store.instance(&dragged.inst).and_then(|s| {
                if !view::can_manage_role(s, dragged.space, dragged.id) {
                    return None;
                }
                s.spaces
                    .get(&dragged.space)
                    .map(|st| reorder_roles(&st.roles, dragged.id, target.id))
            })
        };
        self.send_role_order(&dragged.inst, dragged.space, moves.unwrap_or_default(), cx);
    }

    // ---- channels -----------------------------------------------------------------------------

    pub fn select_settings_channel(
        &mut self,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let (first, roles) = {
            let store = self.core.store();
            let s = store.instance(&inst);
            let first = s
                .and_then(|s| s.channel(channel))
                .and_then(|c| c.overrides.first().map(|o| o.role_id));
            let roles: Vec<(Id, String)> = s
                .and_then(|s| s.spaces.get(&space))
                .map(|st| st.roles.iter().map(|r| (r.id, r.name.clone())).collect())
                .unwrap_or_default();
            (first, roles)
        };
        let current = first.unwrap_or(space);
        // The roles whose overrides can be shown; which have some is said under it, so it
        // stays right as overrides come and go.
        let choices: Vec<DeviceChoice> = roles
            .iter()
            .map(|(id, name)| DeviceChoice {
                value: id.to_string(),
                name: SharedString::from(name.clone()),
            })
            .collect();
        let selected = roles.iter().position(|(id, _)| *id == current).unwrap_or(0);
        let state = cx.new(|cx| {
            SelectState::new(
                choices,
                Some(gpui_kit::component::IndexPath::new(selected)),
                window,
                cx,
            )
        });
        let events = cx.subscribe(
            &state,
            |this, _, event: &SelectEvent<Vec<DeviceChoice>>, cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Ok(role) = value.parse::<u64>()
                {
                    if let Some(page) = this.open_page() {
                        page.override_role = Some(Id::from(role));
                    }
                    cx.notify();
                }
            },
        );
        if let Some(page) = self.open_page() {
            page.channel = Some(channel);
            page.override_role = Some(current);
            page.override_select = Some((state, events));
        }
        cx.notify();
    }

    fn set_override(&mut self, flag: Permissions, tri: Tri, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some(key) = self.open_space_page.clone() else {
            return;
        };
        let Some((channel, role)) = self
            .space_pages
            .get(&key)
            .and_then(|p| Some((p.channel?, p.override_role?)))
        else {
            return;
        };
        let inst = key.0;
        let current = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.channel(channel))
                .and_then(|c| c.overrides.iter().find(|o| o.role_id == role).copied())
        };
        let (allow, deny) = current.map_or_else(Default::default, |o| (o.allow, o.deny));
        let (allow, deny) = tri.apply(allow, deny, flag);
        if allow.is_empty() && deny.is_empty() {
            self.call_status(
                &inst,
                "Permission reset",
                move |r| async move { r.delete_override(channel, role).await },
                cx,
            );
            return;
        }
        let req = OverrideRequest { allow, deny };
        let text = match tri {
            Tri::Allow => "Allowed",
            Tri::Deny => "Denied",
            Tri::Inherit => "Permission reset",
        };
        self.call_status(
            &inst,
            text,
            move |r| async move { r.set_override(channel, role, &req).await },
            cx,
        );
    }

    fn move_channel_step(&mut self, channel: Id, delta: i32, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let moves = {
            let store = self.core.store();
            store
                .instance(&inst)
                .map(|s| view::step_channel(s, space, channel, delta))
                .unwrap_or_default()
        };
        if moves.is_empty() {
            return;
        }
        self.call_status(
            &inst,
            "Channel moved",
            move |r| async move { r.reorder_channels(space, &moves).await },
            cx,
        );
    }

    // ---- members ------------------------------------------------------------------------------

    fn set_member_role(&mut self, user: Id, role: Id, on: bool, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let roles = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.member(space, user))
                .map(|m| m.role_ids.clone())
        };
        let Some(mut roles) = roles else {
            return;
        };
        roles.retain(|r| *r != role);
        if on {
            roles.push(role);
        }
        let req = UpdateMemberRequest {
            nickname: None,
            role_ids: Some(roles),
        };
        self.call_status(
            &inst,
            if on { "Role given" } else { "Role taken away" },
            move |r| async move { r.update_member(space, Some(user), &req).await },
            cx,
        );
    }

    fn patch_voice(
        &mut self,
        user: Id,
        req: VoiceStatePatchRequest,
        ok: &str,
        cx: &mut Context<Self>,
    ) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        self.call_status(
            &inst,
            ok,
            move |r| async move { r.update_voice_state(space, user, &req).await },
            cx,
        );
    }

    /// Menu actions that open or act on the space settings. `false` if this is not one.
    pub fn run_space_action(
        &mut self,
        target: &Target,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match (target.clone(), action) {
            (Target::Space(inst, space), Action::SpaceInfo) => {
                self.open_space_info(inst, space, cx);
            }
            (Target::Space(inst, space), Action::SpaceSettings) => {
                self.open_space_settings(inst, space, Tab::Overview, window, cx);
            }
            (Target::Channel(inst, channel), Action::ChannelPermissions) => {
                let space = self
                    .core
                    .store()
                    .instance(&inst)
                    .and_then(|s| s.space_of(channel));
                if let Some(space) = space {
                    self.open_space_settings(inst, space, Tab::Channels, window, cx);
                    self.select_settings_channel(channel, window, cx);
                }
            }
            (Target::Member(inst, Some(space), user), Action::ManageRoles) => {
                self.open_space_settings(inst, space, Tab::Members, window, cx);
                if let Some(page) = self.open_page() {
                    page.member = Some(user);
                }
            }
            (Target::Role(inst, space, role), Action::ViewServerAs) => {
                // `@everyone` alone is an empty list: it is always counted.
                let roles = if role == space { vec![] } else { vec![role] };
                self.start_view_as(inst, space, ViewAs::Roles(roles), window, cx);
            }
            (Target::Member(inst, Some(space), user), Action::ViewServerAs) => {
                self.start_view_as(inst, space, ViewAs::Member(user), window, cx);
            }
            (Target::Space(inst, space), Action::StopViewingAs) => {
                self.stop_view_as(inst, space, cx);
            }
            (Target::Role(inst, space, role), Action::EditRole) => {
                self.open_space_settings(inst, space, Tab::Roles, window, cx);
                self.select_role(role, window, cx);
            }
            (Target::Role(inst, space, role), Action::DeleteRole) => {
                if let Some(page) = self.space_pages.get_mut(&(inst.clone(), space))
                    && page.role.as_ref().is_some_and(|r| r.id == role)
                {
                    page.role = None;
                }
                self.call_status(
                    &inst,
                    "Role deleted",
                    move |r| async move { r.delete_role(space, role).await },
                    cx,
                );
            }
            (Target::Invite(inst, _, code), Action::CopyInviteLink) => {
                if let Some(link) = self.core.invite_link(&inst, &code) {
                    self.copy(link, "Invite link", cx);
                }
            }
            (Target::Invite(inst, space, code), Action::RevokeInvite) => {
                let core = self.core.clone();
                let target = inst.clone();
                self.run(
                    cx,
                    async move {
                        core.rest(&target)?.delete_invite(&code).await?;
                        Ok::<_, CoreError>(())
                    },
                    move |this, result, _, cx| match result {
                        Ok(()) => this.invite_created(inst, space, cx),
                        Err(err) => this.error(format!("could not revoke: {err}"), cx),
                    },
                );
            }
            _ => return false,
        }
        true
    }

    // ---- drawing ------------------------------------------------------------------------------

    pub fn render_space_settings(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = self.open_space_page.as_ref()?;
        let page = self.space_pages.get(key)?;
        let store = self.core.store();
        let s = store.instance(&page.inst)?;
        let st = s.spaces.get(&page.space)?;
        let tabs = view::space_settings_tabs(s, page.space);
        // A permission taken away while the page is open: the next tab I still have
        // (`check_space_settings` closes the page when none is left).
        let shown = if tabs.contains(&page.tab) {
            page.tab
        } else {
            *tabs.first()?
        };
        let nav: Vec<AnyElement> = tabs
            .into_iter()
            .map(|tab| {
                crate::ui::nav_item(
                    self,
                    tab_icon(tab),
                    tab.title(),
                    shown == tab,
                    format!("space-tab-{}", tab.title()),
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_space_tab(tab, false, cx)))
                .into_any_element()
            })
            .collect();
        let content = match shown {
            Tab::Overview => self.tab_overview(page, s, cx),
            Tab::Roles => self.tab_roles(page, s, cx),
            Tab::Channels => self.tab_channels(page, s, cx),
            Tab::Members => self.tab_members(page, s, cx),
            Tab::Encryption => self.tab_encryption(page, s, cx),
            Tab::Invites => self.tab_invites(page, s, cx),
            Tab::Bans => self.tab_bans(page, s, cx),
            Tab::Reports => self.tab_reports(page, s, cx),
            Tab::Audit => self.tab_audit(page, s, cx),
        };
        Some(frame(
            st.space.name.clone(),
            nav,
            crate::theme::enter(
                gpui_kit::SharedString::from(format!("space-settings-{shown:?}")),
                content,
            ),
            cx.listener(|this, _, _, cx| this.close_space_settings(cx)),
        ))
    }
}

fn space_settings_list_row(title: gpui_kit::Div, detail: AnyElement) -> gpui_kit::Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(8.))
        .py(px(8.))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(title)
                .child(detail),
        )
}

/// A row of the lists here: [`crate::ui::list_row`], a little smaller.
fn list_row(
    shell: &Shell,
    id: String,
    selected: bool,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    crate::ui::list_row(shell, id, selected, 32., cx)
        .rounded(theme::radius_small())
        .text_size(theme::secondary_size())
}

/// A page's title (an item's name).
fn heading(text: String) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .text_size(theme::heading_size())
        .font_weight(FontWeight::MEDIUM)
        .child(text)
        .into_any_element()
}

/// The items of a list tab on one card; each row opens the item's own page (#62).
fn list_card(rows: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .p(px(6.))
        .rounded(theme::radius_large())
        .border_1()
        .border_color(theme::border())
        .bg(theme::sidebar())
        .children(rows)
        .into_any_element()
}

/// The `›` at the end of a row that opens a page.
fn opens() -> impl IntoElement {
    icon(assets::CHEVRON_DOWN, 16., theme::text_tertiary()).with_transformation(
        gpui_kit::Transformation::rotate(gpui_kit::radians(-std::f32::consts::FRAC_PI_2)),
    )
}

/// An item's own page: the line back to its list, its title with buttons on the right, and its
/// parts, in the same centered column as every page.
fn item_page(
    back: AnyElement,
    title: AnyElement,
    actions: AnyElement,
    parts: Vec<AnyElement>,
) -> AnyElement {
    div()
        .id("item-page")
        .flex()
        .flex_col()
        .gap(px(20.))
        .size_full()
        .p(px(32.))
        .overflow_y_scroll()
        .child(page_part(back))
        .child(page_part(crate::settings::title_bar(title, Some(actions))))
        .children(parts.into_iter().map(page_part))
        .into_any_element()
}

impl Shell {
    /// "‹ Roles": back from an item's page to its list; `close` forgets the open item.
    fn back_line(
        &self,
        list: &'static str,
        close: impl Fn(&mut SpacePage) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("item-back")
            .group("item-back")
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(24.))
            .cursor_pointer()
            .text_size(theme::secondary_size())
            .text_color(theme::text_tertiary())
            .hover(|d| d.text_color(theme::accent()))
            .child(
                icon(assets::ARROW_LEFT, 16., theme::text_tertiary())
                    .group_hover("item-back", |s| s.text_color(theme::accent())),
            )
            .child(list)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(page) = this.open_page() {
                    close(page);
                }
                crate::settings::reset_page_scroll();
                cx.notify();
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(id: u64, position: i32) -> Role {
        Role {
            id: Id(id),
            space_id: Id(1),
            name: format!("r{id}"),
            color: None,
            hoist: false,
            mentionable: false,
            position,
            permissions: Permissions::empty(),
        }
    }

    #[test]
    fn a_dropped_role_takes_the_target_place() {
        // Highest first: A(3) B(2) C(1) @everyone(0).
        let roles = [role(10, 3), role(11, 2), role(12, 1), role(1, 0)];
        // A onto C: A goes to the bottom, B and C move up.
        let moves = reorder_roles(&roles, Id(10), Id(12));
        assert_eq!(
            moves,
            [
                RolePosition {
                    id: Id(11),
                    position: 3
                },
                RolePosition {
                    id: Id(12),
                    position: 2
                },
                RolePosition {
                    id: Id(10),
                    position: 1
                },
            ]
        );
        // C onto B: only the two swap.
        assert_eq!(reorder_roles(&roles, Id(12), Id(11)).len(), 2);
        assert!(reorder_roles(&roles, Id(10), Id(10)).is_empty());
        assert!(
            reorder_roles(&roles, Id(10), Id(1)).is_empty(),
            "never onto @everyone"
        );
    }

    #[test]
    fn colors_parse_and_print() {
        assert_eq!(parse_color(""), Ok(None));
        assert_eq!(parse_color("#ff8800"), Ok(Some(0xFF8800)));
        assert_eq!(parse_color("F80"), Ok(Some(0xFF8800)));
        assert_eq!(parse_color("#12345"), Err(()));
        assert_eq!(parse_color("zzzzzz"), Err(()));
        // `from_str_radix` alone would take a sign.
        assert_eq!(parse_color("+12345"), Err(()));
        assert_eq!(parse_color("#+F8"), Err(()));
        assert_eq!(color_hex(0xFF8800), "#FF8800");
    }

    #[test]
    fn override_editing_follows_the_server_rules() {
        let mut s = hermes_client_core::testing::fixtures::store();
        let (space, general) = (Id(10), Id(11));
        let owner = override_access(&s, space, general, space);
        assert!(
            owner.is_some_and(|have| have == Permissions::all()),
            "the owner"
        );

        // Bob owns the space now. I am a moderator (position 2) with Manage channels and Manage
        // roles but not Mention everyone; there is an admin role above me and a helper below.
        let role = |id: u64, position: i32, permissions: Permissions| Role {
            id: Id(id),
            space_id: space,
            name: format!("r{id}"),
            color: None,
            hoist: false,
            mentionable: false,
            position,
            permissions,
        };
        let st = s.spaces.get_mut(&space).unwrap();
        st.space.owner_id = Id(3);
        let everyone = st.roles.pop().unwrap();
        st.roles = vec![
            role(40, 3, Permissions::empty()),
            role(
                41,
                2,
                Permissions::MANAGE_CHANNELS | Permissions::MANAGE_ROLES,
            ),
            role(42, 1, Permissions::empty()),
            everyone,
        ];
        st.members.get_mut(&Id(1)).unwrap().role_ids = vec![Id(41)];
        let have = override_access(&s, space, general, space).expect("@everyone");
        assert!(!have.contains(Permissions::MENTION_EVERYONE));
        assert!(
            override_access(&s, space, general, Id(41)).is_some(),
            "my own role"
        );
        assert!(
            override_access(&s, space, general, Id(42)).is_some(),
            "below mine"
        );
        assert_eq!(
            override_access(&s, space, general, Id(40)),
            None,
            "above mine"
        );

        let send = Permissions::SEND_MESSAGES;
        let everyone_ping = Permissions::MENTION_EVERYONE;
        let access = Some(have);
        assert!(override_change_allowed(access, None, send, Tri::Deny));
        assert!(!override_change_allowed(
            access,
            None,
            everyone_ping,
            Tri::Allow
        ));
        // An override holding a bit I lack can still be emptied, but not changed otherwise.
        let theirs = Override {
            role_id: Id(42),
            allow: everyone_ping,
            deny: Permissions::empty(),
        };
        assert!(override_change_allowed(
            access,
            Some(&theirs),
            everyone_ping,
            Tri::Inherit
        ));
        assert!(!override_change_allowed(
            access,
            Some(&theirs),
            send,
            Tri::Deny
        ));
        assert!(!override_change_allowed(None, None, send, Tri::Deny));

        // Without Manage roles in the channel, nothing.
        let st = s.spaces.get_mut(&space).unwrap();
        st.channels.get_mut(&general).unwrap().overrides = vec![Override {
            role_id: Id(41),
            allow: Permissions::empty(),
            deny: Permissions::MANAGE_ROLES,
        }];
        assert_eq!(override_access(&s, space, general, space), None);
    }

    #[test]
    fn members_filter_and_sort_by_shown_name() {
        let s = hermes_client_core::testing::fixtures::store();
        let names: Vec<String> = filter_members(&s, Id(10), "")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["Bobby", "me"], "case-insensitive order");
        let found = filter_members(&s, Id(10), "BOB");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.user.id, Id(3), "by username too");
        assert!(filter_members(&s, Id(10), "nobody").is_empty());
    }

    #[test]
    fn tri_state_round_trips() {
        let send = Permissions::SEND_MESSAGES;
        let view = Permissions::VIEW_CHANNEL;
        let (allow, deny) = Tri::Deny.apply(Permissions::empty(), Permissions::empty(), view);
        assert_eq!((allow, deny), (Permissions::empty(), view));
        let (allow, deny) = Tri::Allow.apply(allow, deny, send);
        assert_eq!((allow, deny), (send, view));
        let (allow, deny) = Tri::Allow.apply(allow, deny, view);
        assert_eq!((allow, deny), (send | view, Permissions::empty()));
        let ov = Override {
            role_id: Id(1),
            allow,
            deny,
        };
        assert_eq!(Tri::of(Some(&ov), view), Tri::Allow);
        assert_eq!(Tri::of(Some(&ov), Permissions::ATTACH_FILES), Tri::Inherit);
        assert_eq!(Tri::of(None, view), Tri::Inherit);
        let (allow, deny) = Tri::Inherit.apply(allow, deny, view);
        assert_eq!((allow, deny), (send, Permissions::empty()));
    }
}
