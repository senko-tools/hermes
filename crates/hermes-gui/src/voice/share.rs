//! Starting a screen share from voice, and the share preference.

use super::*;

impl Shell {
    /// The panel's share button: asks what to share first; a running share stops right away.
    pub(super) fn share_button(&mut self, cx: &mut Context<Self>) {
        if self.core.sharing_screen() {
            self.stop_share(cx);
            return;
        }
        self.open_share_picker(cx);
    }

    /// The screens that can be shared, listed in the background.
    pub fn load_screens(&mut self, cx: &mut Context<Self>) {
        self.run(
            cx,
            async {
                tokio::task::spawn_blocking(crate::screen::capture::screens)
                    .await
                    .unwrap_or_default()
            },
            |this, screens, window, cx| {
                this.screen_list = screens;
                this.refresh_screen_select(window, cx);
                cx.notify();
            },
        );
    }

    /// What my share keeps when it cannot keep up; a running share follows at once.
    pub fn render_preference_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::screen::capture::{PREFERENCES, Preference};
        let current = Preference::from_config(self.config.voice.share_preference);
        div()
            .flex()
            .gap(px(4.))
            .children(PREFERENCES.into_iter().enumerate().map(|(n, preference)| {
                crate::ui::chip(
                    self,
                    ("preference", n),
                    preference.label(),
                    preference == current,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    let value = preference.config_value();
                    this.set_config(|c| c.voice.share_preference = value, cx);
                    if let Some(capture) = &this.capture {
                        capture.set_preference(preference);
                    }
                    cx.notify();
                }))
            }))
            .into_any_element()
    }
}
