//! "Server info": what a server is, for members who cannot change anything in its settings
//! (#82): its name and description, its owner, how many members it has, and my roles there.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, SharedString, div};
use hermes_client_core::InstanceId;
use hermes_client_core::proto::id::Id;

use crate::assets;
use crate::modal::{dialog_closed_outside, heading, paragraph};
use crate::shell::Shell;
use crate::theme::{self, px};

/// The popup's id, for its animations and `close_later`.
pub const POPUP: &str = "space-info";
const WIDTH: f32 = 400.;

/// A line of the popup: what it is, then the value.
fn fact(name: &'static str, value: impl Into<SharedString>) -> AnyElement {
    div()
        .flex()
        .gap(px(12.))
        .text_size(theme::secondary_size())
        .child(
            div()
                .w(px(96.))
                .flex_shrink_0()
                .text_color(theme::text_tertiary())
                .child(name),
        )
        .child(div().flex_1().min_w_0().child(value.into()))
        .into_any_element()
}

impl Shell {
    pub fn open_space_info(&mut self, inst: InstanceId, space: Id, cx: &mut Context<Self>) {
        self.cancel_closing(POPUP);
        self.space_info = Some((inst, space));
        cx.notify();
    }

    pub fn close_space_info(&mut self, cx: &mut Context<Self>) {
        self.close_later(POPUP, |s| s.space_info = None, cx);
        cx.notify();
    }

    pub fn render_space_info(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (inst, space) = self.space_info.as_ref()?;
        let store = self.core.store();
        let s = store.instance(inst)?;
        let st = s.spaces.get(space)?;
        let owner = s.display_name(Some(*space), st.space.owner_id);
        let mine: Vec<String> = s
            .me_id()
            .and_then(|me| st.members.get(&me))
            .map(|me| {
                // Highest first, as the member list shows them; @everyone goes without saying.
                let mut roles: Vec<_> = st
                    .roles
                    .iter()
                    .filter(|r| !r.is_everyone() && me.role_ids.contains(&r.id))
                    .collect();
                roles.sort_by_key(|r| std::cmp::Reverse(r.position));
                roles.into_iter().map(|r| r.name.clone()).collect()
            })
            .unwrap_or_default();
        let members = st.members.len();
        let close = crate::ui::tip_button(self, "space-info-close", assets::CLOSE, "Close", cx)
            .on_click(cx.listener(|this, _, _, cx| this.close_space_info(cx)));
        let mut card = div().flex().flex_col().gap(px(14.)).child(
            div()
                .flex()
                .items_start()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(heading(st.space.name.clone()))
                        .when_some(
                            st.space.description.clone().filter(|d| !d.is_empty()),
                            |d, text| d.child(paragraph(text)),
                        ),
                )
                .child(close),
        );
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(fact("Owner", owner))
                .child(fact(
                    "Members",
                    format!("{members} member{}", if members == 1 { "" } else { "s" }),
                ))
                .child(fact(
                    "Your roles",
                    if mine.is_empty() {
                        "None".to_owned()
                    } else {
                        mine.join(", ")
                    },
                )),
        );
        Some(dialog_closed_outside(
            POPUP,
            WIDTH,
            card,
            Box::new(cx.listener(|this, _, _, cx| this.close_space_info(cx))),
        ))
    }
}
