//! Viewing a server as a role or member (#96): the preview itself lives in the store
//! (`InstanceStore::view_as`); here it is started and stopped, announced by a notice that stays
//! until it is stopped, and anything that would act with my own permissions is refused.

use gpui_kit::component::button::Button;
use gpui_kit::prelude::*;
use gpui_kit::{Context, Window};
use hermes_client_core::InstanceId;
use hermes_client_core::proto::id::Id;
use hermes_client_core::store::ViewAs;
use hermes_client_core::view;

use crate::notice::{Notice, Severity};
use crate::shell::{Selected, Shell};

impl Shell {
    /// Shows `space` as `who` sees it, and goes to it so the channel list shows the difference.
    pub fn start_view_as(
        &mut self,
        inst: InstanceId,
        space: Id,
        who: ViewAs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.core.set_view_as(&inst, space, Some(who)) {
            self.error("Viewing a server as someone else needs Manage roles", cx);
            return;
        }
        if self.open_space_page.is_some() {
            self.close_space_settings(cx);
        }
        self.select_space(inst, space, window, cx);
    }

    pub fn stop_view_as(&mut self, inst: InstanceId, space: Id, cx: &mut Context<Self>) {
        self.core.set_view_as(&inst, space, None);
        cx.notify();
    }

    /// Who `space` is previewed as, for the notice and the refusals.
    pub fn previewing(&self, inst: &InstanceId, space: Id) -> Option<String> {
        let store = self.core.store();
        view::previewing(store.instance(inst)?, space)
    }

    /// Refuses (with a notice) what would act in a previewed space with my own permissions.
    pub fn refused_while_previewing(
        &mut self,
        inst: &InstanceId,
        space: Id,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(who) = self.previewing(inst, space) else {
            return false;
        };
        self.info(
            format!("Previewing as {who}: stop the preview to do this"),
            cx,
        );
        true
    }

    /// [`Shell::refused_while_previewing`] for something done in a channel.
    pub fn refused_in_channel(
        &mut self,
        inst: &InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> bool {
        let space = self
            .core
            .store()
            .instance(inst)
            .and_then(|s| s.space_of(channel));
        space.is_some_and(|space| self.refused_while_previewing(inst, space, cx))
    }

    /// "Viewing Friends as Guest", while the previewed server is open. It has no close button:
    /// only Stop ends it.
    pub(crate) fn view_as_notice(&self, cx: &mut Context<Self>) -> Option<Notice> {
        let Selected::Space(inst, space) = &self.selected else {
            return None;
        };
        let who = self.previewing(inst, *space)?;
        let name = {
            let store = self.core.store();
            store
                .instance(inst)
                .and_then(|s| s.spaces.get(space))
                .map(|s| s.space.name.clone())
                .unwrap_or_default()
        };
        let (inst, space) = (inst.clone(), *space);
        Some(
            Notice::new(
                "view-as",
                Severity::Info,
                format!(
                    "Viewing {name} as {who}. Nothing you could not see yourself is shown, and \
                     nothing can be changed until you stop."
                ),
            )
            .button(
                Button::new("view-as-stop")
                    .cursor_pointer()
                    .label("Stop")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.stop_view_as(inst.clone(), space, cx);
                    })),
            ),
        )
    }
}
