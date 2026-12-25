//! The space settings page (PLAN.md sections 15.1 and 15.4), over the whole window: Overview, Roles,
//! Channels & permissions, Members, Invites, Bans and Audit log. Everything is read from the store;
//! the invite, ban and audit lists are loaded over REST when their tab opens. Changes go through
//! REST and come back as gateway events, so the store stays the only source of truth.
//! Parts: `perms`, `model`, `audit`, `actions` and `frame`, then one file per tab (`overview`,
//! `roles`, `channels`, `members`, `lists`).

use crate::ui::ButtonKind;
use gpui_kit::component::input::{InputEvent, InputState};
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

mod bots;
mod channels;
mod emoji;
mod lists;
mod members;
mod overview;
mod roles;
mod webhooks;

/// How many members the list shows at first, and how many more each "Show more" adds.
const MEMBER_PAGE: usize = 50;
/// Preset colors offered next to the hex field.
const SWATCHES: [u32; 12] = [
    0x1ABC9C, 0x2ECC71, 0x3498DB, 0x9B59B6, 0xE91E63, 0xF1C40F, 0xE67E22, 0xE74C3C, 0x95A5A6,
    0x607D8B, 0x11806A, 0x206694,
];

/// The page's tabs; which ones I see is `view::space_settings_tabs` (#82).
pub use hermes_client_core::view::SpaceTab as Tab;

mod actions;
mod audit;
mod frame;
mod model;
mod perms;
pub use audit::*;
use frame::*;
pub use model::*;
pub use perms::*;

fn tab_icon(tab: Tab) -> &'static str {
    match tab {
        Tab::Overview => assets::INFO,
        Tab::Emoji => assets::EMOJI,
        Tab::Roles => assets::SHIELD,
        Tab::Channels => assets::POUND,
        Tab::Members => assets::USERS,
        Tab::Bots => assets::ROBOT,
        Tab::Encryption => assets::LOCK,
        Tab::Invites => assets::LINK,
        Tab::Bans => assets::BAN,
        Tab::Reports => assets::BELL,
        Tab::Audit => assets::FILE,
    }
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
    webhooks: webhooks::Webhooks,
    _inputs: Vec<Subscription>,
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
                    webhooks: Default::default(),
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
        self.cancel_closing(crate::settings::LEAVING);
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

    // ---- roles --------------------------------------------------------------------------------

    // ---- channels -----------------------------------------------------------------------------

    // ---- members ------------------------------------------------------------------------------

    // ---- drawing ------------------------------------------------------------------------------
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
