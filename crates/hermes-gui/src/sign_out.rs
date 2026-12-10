//! "Sign out" asks first, in a small card beside what was clicked (the user panel, a server
//! menu, the button in Settings) instead of a dialog over the whole window.

use crate::menu_entries::{Action, Target};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, FontWeight, Window, div};
use hermes_client_core::InstanceId;

use crate::shell::Shell;
use crate::theme::{self, px};

/// The card's id, for its animation and `close_later`.
pub const POPUP: &str = "sign-out-in";
const WIDTH: f32 = 260.;

impl Shell {
    /// Asks whether to sign out of `inst`. The card hugs the menu that offered it, else what
    /// was clicked.
    pub fn ask_sign_out(&mut self, inst: InstanceId, window: &Window, cx: &mut Context<Self>) {
        let from = if self.menu.is_some() {
            self.menu_from
        } else {
            self.popup_from(window.mouse_position())
        };
        self.cancel_closing(POPUP);
        self.sign_out = Some((inst, from));
        cx.notify();
    }

    pub fn close_sign_out(&mut self, cx: &mut Context<Self>) {
        self.close_later(POPUP, |s| s.sign_out = None, cx);
        cx.notify();
    }

    pub fn render_sign_out(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (inst, from) = self.sign_out.as_ref()?;
        let who = self
            .config
            .instances
            .iter()
            .find(|e| &e.id == inst)
            .map(|e| format!("@{} on {}", e.username, self.core.server_address(inst)))
            .unwrap_or_else(|| inst.to_string());
        let target = Target::Instance(inst.clone());
        let cancel = Button::new("sign-out-cancel")
            .cursor_pointer()
            .label("Cancel")
            .on_click(cx.listener(|this, _, _, cx| this.close_sign_out(cx)));
        let ok = Button::new("sign-out-ok")
            .cursor_pointer()
            .label("Sign out")
            .danger()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.close_sign_out(cx);
                this.run_action(target.clone(), Action::LogOut, window, cx);
            }));
        Some(crate::modal::popup(
            POPUP,
            *from,
            WIDTH,
            self.viewport,
            div()
                .id("sign-out")
                .occlude()
                .flex()
                .flex_col()
                .gap(px(10.))
                .w(px(WIDTH))
                .p(px(12.))
                .rounded(theme::row_radius())
                .bg(theme::sidebar())
                .border_1()
                .border_color(theme::border())
                .shadow_lg()
                .font_family(theme::font())
                .text_color(theme::text())
                .text_size(theme::secondary_size())
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_sign_out(cx)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().font_weight(FontWeight::MEDIUM).child("Sign out?"))
                        .child(div().text_color(theme::text_secondary()).child(who))
                        .child(
                            div()
                                .text_size(theme::caption_size())
                                .text_color(theme::text_tertiary())
                                .child(
                                    "You can sign in again any time. Direct messages sent to you \
                                     meanwhile can't be read on this device.",
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(6.))
                        .child(cancel)
                        .child(ok),
                ),
        ))
    }
}
