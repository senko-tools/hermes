//! Home's rows: direct messages and requests.

use super::*;

impl Shell {
    /// Friends is open: the DMs, or the way in when no instance is saved.
    pub(super) fn home_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let instances = self.core.instance_ids();
        if instances.is_empty() {
            return vec![
                crate::ui::list_row(self, "add-instance", false, theme::ROW_HEIGHT, cx)
                    .aria_label("Add an account")
                    .child(icon(assets::PLUS, theme::ROW_ICON, theme::text_secondary()))
                    .child("Add an account")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_add_instance(String::new(), window, cx);
                    }))
                    .into_any_element(),
            ];
        }
        let mut rows = self.instance_notices(cx);
        let many = instances.len() > 1;
        let selected = self.open_page_channel();
        let tree_rows: Vec<Row> = {
            let store = self.core.store();
            let core = &self.core;
            let speaking = |i: &str, u| core.is_speaking(i, u);
            let mut out = Vec::new();
            if many {
                // Several accounts: one list, newest first (#100).
                let accounts: Vec<(&InstanceId, _)> = instances
                    .iter()
                    .filter_map(|inst| store.instance(inst).map(|s| (inst, s)))
                    .collect();
                tree::merged_dm_rows(&accounts, selected.as_ref(), &speaking, &mut out);
            } else {
                for inst in &instances {
                    if let Some(s) = store.instance(inst) {
                        let here = selected
                            .as_ref()
                            .filter(|(i, _)| i == inst)
                            .map(|(_, c)| *c);
                        tree::dm_rows(s, inst, here, &speaking, &mut out);
                    }
                }
            }
            out
        };
        rows.push(if many {
            self.dm_heading_with_new(cx)
        } else {
            section_heading("DIRECT MESSAGES")
        });
        rows.extend(
            tree_rows
                .into_iter()
                .map(|r| self.render_tree_row(r, many, cx)),
        );
        rows
    }

    /// "DIRECT MESSAGES" with a plus that starts a new one, on whichever account (#100).
    pub(super) fn dm_heading_with_new(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .pl(px(8.))
            .pr(px(4.))
            .py(px(2.))
            .text_size(theme::caption_size())
            .text_color(theme::text_tertiary())
            .child(div().flex_1().child("DIRECT MESSAGES"))
            .child(
                crate::ui::tip_button(self, "dm-new", assets::PLUS, "New message", cx).on_click(
                    cx.listener(|this, _, window, cx| {
                        let inst = this.default_account();
                        if let Some(inst) = inst {
                            this.open_new_dm(inst, window, cx);
                        }
                    }),
                ),
            )
            .into_any_element()
    }

    /// The account something new starts on when nothing says which: the one of the open chat
    /// or server, else the first one connected.
    pub fn default_account(&self) -> Option<InstanceId> {
        let here = match (&self.page, &self.selected) {
            (Page::Chat(inst, _) | Page::Voice(inst, _), _) | (_, Selected::Space(inst, _)) => {
                Some(inst.clone())
            }
            _ => None,
        };
        let ids = self.core.instance_ids();
        here.filter(|i| ids.contains(i))
            .or_else(|| {
                ids.iter()
                    .find(|i| self.core.status(i) == ConnStatus::Connected)
                    .cloned()
            })
            .or_else(|| ids.first().cloned())
    }

    pub(super) fn dm_avatar(&self, inst: &str, peer: Option<Id>) -> AnyElement {
        let store = self.core.store();
        let s = store.instance(inst);
        let user = peer.and_then(|p| s.and_then(|s| s.user(p)));
        match (peer, s) {
            (Some(peer), Some(s)) => {
                self.avatar_with_status(inst, user, theme::AVATAR_SMALL, s.status(peer))
            }
            _ => self.avatar(inst, None, theme::AVATAR_SMALL),
        }
    }
}
