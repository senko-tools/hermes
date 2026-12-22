//! The Emoji tab: the server's own emoji.

use super::*;

impl Shell {
    pub(super) fn tab_emoji(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (inst, space) = (page.inst.clone(), page.space);
        let add_inst = inst.clone();
        let add = crate::ui::button(
            self,
            "emoji-add",
            "Add emoji…",
            ButtonKind::Primary,
            true,
            move |this, _, cx| this.add_emojis(add_inst.clone(), space, cx),
            cx,
        )
        .into_any_element();
        let text = Some(
            "Members can use these in messages and reactions anywhere here. The pictures and names \
             are not encrypted: the server can see them, but not which messages they are in.",
        );
        let emojis = &s.spaces[&space].emojis;
        if emojis.is_empty() {
            let none =
                "No emoji yet. PNG, JPEG, WebP and GIF pictures work; square ones look best.";
            return page_body_with("Emoji", Some(add), text, vec![muted(none)]);
        }
        let rows = emojis.iter().map(|emoji| {
            let id = emoji.id;
            let (rename, remove) = (inst.clone(), inst.clone());
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .py(px(8.))
                .child(self.emoji_face(&inst, &emoji.token(), 32.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(format!(":{}:", emoji.name)),
                )
                .child(crate::ui::button(
                    self,
                    format!("emoji-rename-{id}"),
                    "Rename",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        this.open_form_rename_emoji(rename.clone(), space, id, window, cx);
                    },
                    cx,
                ))
                .child(crate::ui::button(
                    self,
                    format!("emoji-remove-{id}"),
                    "Remove",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        this.open_form_remove_emoji(remove.clone(), space, id, window, cx);
                    },
                    cx,
                ))
                .into_any_element()
        });
        let rows = vec![group_card(rows.collect()).into_any_element()];
        page_body_with("Emoji", Some(add), text, rows)
    }
}
