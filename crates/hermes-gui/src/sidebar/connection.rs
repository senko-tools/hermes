//! How the connection looks: the icon, its tooltip and the notices about it.

use super::*;

/// A lost connection shows as reconnecting only after this long: resuming takes a moment.
pub const RECONNECTING_AFTER: std::time::Duration = std::time::Duration::from_secs(3);

/// The chat's "reconnecting" banner waits this long.
pub const BANNER_AFTER: std::time::Duration = std::time::Duration::from_secs(15);

/// What the connection icon in the user panel shows, over all instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnLook {
    Connected,
    /// Lost for at least [`RECONNECTING_AFTER`] and trying again.
    Reconnecting,
    /// Needs the person (sign in again, update, check the address).
    Disconnected,
    /// Every instance is offline on request.
    Offline,
}

impl ConnLook {
    /// From each instance's status and how long it has been down.
    pub fn of(states: &[(ConnStatus, Option<std::time::Duration>)]) -> ConnLook {
        if states.is_empty() {
            return ConnLook::Offline;
        }
        let mut look = ConnLook::Connected;
        for (status, down) in states {
            match status {
                ConnStatus::Failed { .. } | ConnStatus::LoggedOut => {
                    return ConnLook::Disconnected;
                }
                ConnStatus::Connecting | ConnStatus::Reconnecting { .. }
                    if down.is_some_and(|d| d >= RECONNECTING_AFTER) =>
                {
                    look = ConnLook::Reconnecting;
                }
                _ => {}
            }
        }
        if states.iter().all(|(s, _)| *s == ConnStatus::Offline) {
            return ConnLook::Offline;
        }
        look
    }

    pub(super) fn icon(self) -> &'static str {
        match self {
            ConnLook::Connected => assets::LAN_CONNECT,
            ConnLook::Reconnecting => assets::LAN_PENDING,
            ConnLook::Disconnected | ConnLook::Offline => assets::LAN_DISCONNECT,
        }
    }

    pub(super) fn color(self) -> gpui_kit::Rgba {
        match self {
            // Quiet: it is the normal case.
            ConnLook::Connected => gpui_kit::Rgba {
                a: 0.55,
                ..theme::success()
            },
            ConnLook::Reconnecting => theme::warning(),
            ConnLook::Disconnected => theme::danger(),
            ConnLook::Offline => theme::text_tertiary(),
        }
    }
}

/// How an account's connection is, for its line in the connection icon's tooltip.
pub(super) fn status_line(status: &ConnStatus) -> String {
    match status {
        ConnStatus::Connected => "connected".into(),
        ConnStatus::Connecting => "connecting…".into(),
        ConnStatus::Reconnecting { attempt } => format!("reconnecting (try {attempt})…"),
        ConnStatus::Failed { reason } => reason.clone(),
        ConnStatus::LoggedOut => "signed out".into(),
        ConnStatus::Offline => "offline".into(),
    }
}

impl Shell {
    /// Instances that need the person: signing in again, or a connection that gave up. A
    /// connection that is only reconnecting shows in the user panel's connection icon instead.
    pub(super) fn instance_notices(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for inst in self.core.instance_ids() {
            let status = self.core.status(&inst);
            let text = match &status {
                ConnStatus::Connected
                | ConnStatus::Offline
                | ConnStatus::Connecting
                | ConnStatus::Reconnecting { .. } => continue,
                ConnStatus::Failed { reason } => {
                    format!("{}: {reason}", self.core.account_label(&inst))
                }
                // "Sign in" goes after the name on its own, so a long name never cuts it off.
                ConnStatus::LoggedOut => self.core.account_label(&inst),
            };
            let logged_out = status == ConnStatus::LoggedOut;
            let id = SharedString::from(format!("notice-{inst}"));
            let target = Target::Instance(inst.clone());
            let element = crate::ui::list_row(self, id, false, theme::ROW_HEIGHT, cx)
                .aria_label(if logged_out {
                    format!("{text}: sign in")
                } else {
                    text.clone()
                })
                .text_size(theme::secondary_size())
                .text_color(if logged_out {
                    theme::accent()
                } else {
                    theme::text_tertiary()
                })
                .child(icon(assets::SERVER, 16., theme::text_tertiary()))
                .child(div().flex_1().min_w_0().truncate().child(text))
                .when(logged_out, |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .font_weight(FontWeight::BOLD)
                            .child("Sign in"),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if logged_out {
                        this.sign_in(&inst, window, cx);
                    }
                }));
            rows.push(self.with_menu(element, target, cx).into_any_element());
        }
        rows
    }

    /// Between my name and the buttons: how the connection to the instances is. Its slot never
    /// changes size, so nothing moves when it does.
    pub(super) fn render_connection_icon(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let instances = self.core.instance_ids();
        let states: Vec<(ConnStatus, Option<std::time::Duration>)> = instances
            .iter()
            .map(|inst| (self.core.status(inst), self.core.down_for(inst)))
            .collect();
        let look = ConnLook::of(&states);
        let tip: SharedString = if instances.is_empty() {
            "No account".into()
        } else {
            instances
                .iter()
                .zip(&states)
                .map(|(inst, (status, _))| {
                    let status = if *status == ConnStatus::Offline && self.core.is_paused(inst) {
                        "paused".to_owned()
                    } else {
                        status_line(status)
                    };
                    let line = format!("{}: {status}", self.core.account_label(inst));
                    match self.core.connected_over(inst) {
                        Some(family) => format!("{line} over {family}"),
                        None => line,
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                .into()
        };
        let glyph = icon(look.icon(), 16., look.color());
        let glyph = if look == ConnLook::Reconnecting {
            glyph
                .with_animation(
                    "connection-pulse",
                    gpui_kit::Animation::new(std::time::Duration::from_millis(1600)).repeat(),
                    |svg, t| {
                        // Slowly between full and faint and back.
                        let wave = (t * std::f32::consts::TAU).cos() * 0.5 + 0.5;
                        svg.opacity(0.35 + 0.65 * wave)
                    },
                )
                .into_any_element()
        } else {
            glyph.into_any_element()
        };
        let button = div()
            .id("connection")
            .role(gpui_kit::Role::Button)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(20.))
            .rounded(theme::radius_small())
            .when(look != ConnLook::Connected, |d| {
                d.cursor_pointer().hover_fill(self, theme::hover(), cx)
            })
            .child(glyph)
            .tip(tip)
            .on_click(cx.listener(|this, _, _, cx| {
                for inst in this.core.instance_ids() {
                    let status = this.core.status(&inst);
                    if matches!(
                        status,
                        ConnStatus::Connected | ConnStatus::LoggedOut | ConnStatus::Failed { .. }
                    ) || this.core.is_paused(&inst)
                    {
                        continue;
                    }
                    if let Err(err) = this.core.set_online(&inst, true) {
                        this.error(format!("could not reconnect: {err}"), cx);
                    }
                }
                cx.notify();
            }));
        crate::ui::quiet_tab_stop(button, self, &"connection".into(), cx)
    }
}
