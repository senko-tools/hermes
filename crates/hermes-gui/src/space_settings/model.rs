//! Plain helpers for the page: role colours and order, and the member filter.

use super::*;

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
