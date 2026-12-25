//! The question before a plugin runs for the first time, or after its files changed.

use super::*;
use crate::modal::{dialog, error_line, heading, paragraph};
use crate::theme::{self, px};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, div};

pub const DIALOG: &str = "plugin-consent";
/// Where the answer weighs more, the button waits this long.
const THINK: Duration = Duration::from_secs(4);

/// What it could give away and to whom, in one sentence.
fn leak(plugin: &Plugin) -> Option<String> {
    let manifest = &plugin.manifest;
    if manifest.program.is_some() {
        return Some(
            "This plugin is a program with full access to your computer. It can read all your \
             messages, files and passwords, and send them anywhere."
                .into(),
        );
    }
    manifest.can_leak().then(|| {
        let to = match manifest.sites() {
            [] => "any website it opens".to_owned(),
            sites if manifest.allows(Permission::LinksOpen) => {
                format!("{}, and any website it opens", sites.join(", "))
            }
            sites => sites.join(", "),
        };
        format!(
            "This plugin can read messages and use the internet. What it reads could reach \
             {to}, also from encrypted chats."
        )
    })
}

impl Shell {
    pub(super) fn ask_plugin(&mut self, plugin: Plugin, cx: &mut Context<Self>) {
        let changed = self.plugins.grants.changed(&plugin);
        let waits = leak(&plugin).is_some();
        self.cancel_closing(DIALOG);
        self.plugins.asking = Some(Asking {
            plugin,
            changed,
            since: Instant::now(),
        });
        if waits {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(THINK).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn plugin_question_open(&self) -> bool {
        self.plugins.asking.is_some()
    }

    pub(crate) fn close_plugin_question(&mut self, cx: &mut Context<Self>) {
        self.close_later(DIALOG, |s| s.plugins.asking = None, cx);
    }

    fn allow_plugin(&mut self, cx: &mut Context<Self>) {
        // What was shown is what runs, whatever happened to the files meanwhile.
        let Some(plugin) = self.plugins.asking.as_ref().map(|a| a.plugin.clone()) else {
            return;
        };
        let id = plugin.manifest.id.clone();
        self.close_plugin_question(cx);
        self.plugins.failures.remove(&id);
        self.plugins.trouble.remove(&id);
        self.save_grants(|g| g.allow(&plugin), cx);
        self.stop_plugin(&id, cx);
        self.plugins.details = Some(id);
        self.start_plugin(plugin, cx);
        self.plugins_changed(cx);
    }

    pub(crate) fn render_plugin_question(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let asking = self.plugins.asking.as_ref()?;
        let manifest = &asking.plugin.manifest;
        let leak = leak(&asking.plugin);
        let ready = leak.is_none() || asking.since.elapsed() >= THINK;
        let list = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .children(manifest.permissions.iter().map(|(permission, ask)| {
                let mut what = permission.says().to_owned();
                if !ask.sites.is_empty() {
                    what = format!("{what}: {}", ask.sites.join(", "));
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(div().text_size(theme::body_size()).child(what))
                    .when(!ask.why.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(theme::secondary_size())
                                .text_color(theme::text_tertiary())
                                .child(format!("\u{201c}{}\u{201d}", ask.why)),
                        )
                    })
            }));
        let by = match manifest.author.is_empty() {
            true => format!("Version {}", manifest.version),
            false => format!("Version {} by {}", manifest.version, manifest.author),
        };
        let nothing = manifest.permissions.is_empty() && manifest.program.is_none();
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(
                crate::ui::Button::new("plugin-no", "Leave it off")
                    .on_click(|this, _, cx| this.close_plugin_question(cx))
                    .render(self, cx),
            )
            .child({
                let button = crate::ui::Button::new("plugin-yes", "Turn on").enabled(ready);
                let button = match leak.is_some() {
                    true => button.danger(),
                    false => button.primary(),
                };
                button
                    .on_click(|this, _, cx| this.allow_plugin(cx))
                    .render(self, cx)
            });
        let title = match asking.changed {
            true => format!("{} was changed. Turn it on again?", manifest.name),
            false => format!("Turn on {}?", manifest.name),
        };
        Some(dialog(
            DIALOG,
            460.,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(heading(title))
                .child(paragraph(by))
                .when(!manifest.permissions.is_empty(), |d| {
                    d.child(paragraph("It wants to:")).child(list)
                })
                .when(nothing, |d| {
                    d.child(paragraph("It does not ask for anything."))
                })
                .children(leak.map(|text| error_line(self, "plugin-leak", text, cx)))
                .when(manifest.program.is_none(), |d| {
                    d.child(paragraph(
                        "It never gets your password, keys or files. If its files change, \
                         Hermes asks again.",
                    ))
                })
                .child(buttons),
        ))
    }
}
