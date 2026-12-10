//! A channel's permission overrides: the three states of a box and what may be changed.

use super::*;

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
