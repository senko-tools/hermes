//! The audit log: loading it, and each entry said in words.

use super::*;

pub(super) const AUDIT_PAGE: u32 = 50;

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
        A::EmojiCreate => format!(
            "added the emoji :{}:",
            detail_name.clone().unwrap_or_default()
        ),
        A::EmojiUpdate => format!(
            "renamed an emoji to :{}:",
            detail_name.clone().unwrap_or_default()
        ),
        A::EmojiDelete => format!(
            "removed the emoji :{}:",
            detail_name.clone().unwrap_or_default()
        ),
        A::WebhookCreate => format!(
            "made the webhook {} in {t}",
            detail_name.clone().unwrap_or_default()
        ),
        A::WebhookDelete => format!(
            "deleted the webhook {} in {t}",
            detail_name.clone().unwrap_or_default()
        ),
        A::BotAdd => format!("added the bot {t}"),
        A::BotUpdate => format!("changed what the bot {t} may do"),
        A::BotRemove => format!("removed the bot {t}"),
        A::Unknown => format!("did something this version of Hermes doesn't know ({t})"),
    };
    let what = match (&entry.action, entry.details["reads"].as_bool()) {
        (A::BotUpdate, Some(reads)) => {
            let id = entry.details["channel_id"]
                .as_str()
                .and_then(|c| c.parse().ok());
            let name = id.and_then(|id| s.channel(id)).and_then(|c| c.name.clone());
            let channel = name.map_or_else(|| "a channel".to_owned(), |name| format!("#{name}"));
            let how = if reads { "let" } else { "stopped" };
            let to = if reads { "read" } else { "reading" };
            return (
                format!("{actor} {how} the bot {t} {to} {channel}"),
                String::new(),
            );
        }
        _ => what,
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

pub(super) fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

impl Shell {
    pub(super) fn load_audit(&mut self, before: Option<Id>, cx: &mut Context<Self>) {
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
}
