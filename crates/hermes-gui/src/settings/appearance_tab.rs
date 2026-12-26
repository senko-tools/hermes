//! Appearance.

use super::*;
use crate::ui::{ButtonKind, DropWidth, Segment};

impl Shell {
    pub(super) fn slider(&self, page: &SettingsPage, kind: SliderKind) -> AnyElement {
        page.sliders.iter().find(|(k, _)| *k == kind).map_or_else(
            || div().into_any_element(),
            |(_, state)| {
                div()
                    .w_full()
                    .child(
                        Slider::new(state)
                            .cursor_pointer()
                            .accessibility_label(kind.name()),
                    )
                    .into_any_element()
            },
        )
    }

    pub(super) fn tab_appearance(&self, page: &SettingsPage, cx: &mut Context<Self>) -> AnyElement {
        let config = &self.config;
        let cards = self
            .theme_previews
            .iter()
            .enumerate()
            .map(|(n, (name, loaded))| {
                let chosen = name == self.shown_theme();
                let value = name.clone();
                let key = format!("theme-card-{n}");
                let card = theme_card(n, name, loaded, chosen, self.is_hovered(&key));
                let tab_key = SharedString::from(key.clone());
                crate::ui::quiet_tab_stop(card, self, &tab_key, cx)
                    .on_hover(self.track_hover(key, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_theme(value.clone(), cx);
                    }))
            });
        let theme_group = group_with(
            "Theme",
            div()
                .flex()
                .gap(px(8.))
                .child(crate::ui::button(
                    self,
                    "themes-folder",
                    "Open themes folder",
                    ButtonKind::Secondary,
                    true,
                    |this, _, cx| {
                        if let Some(paths) = this.core.paths() {
                            let dir = paths.dir.join(theme::THEMES_DIR);
                            let _ = std::fs::create_dir_all(&dir);
                            if let Err(err) = crate::open::path(&dir) {
                                this.error(format!("could not open {}: {err}", dir.display()), cx);
                            }
                        }
                    },
                    cx,
                ))
                .child(crate::ui::button(
                    self,
                    "themes-copy",
                    "Copy current theme",
                    ButtonKind::Secondary,
                    true,
                    |this, _, cx| match this.copy_theme(cx) {
                        Ok(name) => this.set_theme(name, cx),
                        Err(err) => this.error(format!("theme not copied: {err}"), cx),
                    },
                    cx,
                ))
                .into_any_element(),
            // The cards and their note are one part of the card: no line between them.
            vec![
                setting_fit(
                    "Follow the system",
                    match (config.general.theme_follows_system, self.system_dark) {
                        (false, _) => {
                            "One theme while the system is light, another while it is dark."
                        }
                        (true, true) => "The system is dark now: the theme you pick is for dark.",
                        (true, false) => {
                            "The system is light now: the theme you pick is for light."
                        }
                    },
                    crate::ui::switch(
                        self,
                        "theme-follows-system",
                        config.general.theme_follows_system,
                        true,
                        |this, _, cx| {
                            this.set_config(
                                |c| {
                                    c.general.theme_follows_system =
                                        !c.general.theme_follows_system;
                                },
                                cx,
                            );
                            this.reload_theme(cx);
                        },
                        cx,
                    )
                    .aria_label("Follow the system"),
                ),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .py(px(12.))
                    .child(div().flex().flex_wrap().gap(px(8.)).children(cards))
                    .child(muted(
                        "Your own themes are .toml files in the themes folder.",
                    ))
                    .into_any_element(),
            ],
        );
        let shown_px = i32::from(config.font.size) + 3;
        let text_group = group(
            "Text",
            vec![
                setting_pair(
                    setting_below(
                        "Font",
                        "Any font installed on this computer.",
                        crate::ui::dropdown("Font", &page.font, DropWidth::Wide).w_full(),
                    ),
                    setting_below(
                        "Font size",
                        &format!("{shown_px} px"),
                        self.slider(page, SliderKind::FontSize),
                    ),
                ),
                self.more(
                    "appearance-text",
                    "More text options",
                    |cx| {
                        vec![
                            setting_fit(
                                "Code font",
                                "For code blocks.",
                                crate::ui::dropdown(
                                    "Code font",
                                    &page.mono_font,
                                    DropWidth::Medium,
                                ),
                            ),
                            setting_fit(
                                "Size of titles",
                                "",
                                crate::ui::segmented(
                                    self,
                                    "heading-extra",
                                    TITLE_SIZES
                                        .iter()
                                        .map(|(_, name, size)| {
                                            Segment::with(title_preview(*size), *name)
                                        })
                                        .collect(),
                                    TITLE_SIZES
                                        .iter()
                                        .position(|(e, _, _)| *e == config.font.heading_extra),
                                    true,
                                    |this, n, _, cx| {
                                        let extra = TITLE_SIZES[n].0;
                                        this.set_config(|c| c.font.heading_extra = extra, cx);
                                    },
                                    cx,
                                ),
                            ),
                        ]
                    },
                    cx,
                ),
            ],
        );
        let scale = self.ui_scale_draft.unwrap_or(config.font.ui_scale);
        // The slider is the setting; the presets under it set it in one click.
        let presets =
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .children(SCALE_PRESETS.iter().enumerate().map(|(n, value)| {
                    let chosen = (config.font.ui_scale - value).abs() < 0.001
                        && self.ui_scale_draft.is_none();
                    let value = *value;
                    crate::ui::chip(
                        self,
                        SharedString::from(format!("scale-preset-{n}")),
                        format!("{:.0}%", value * 100.),
                        chosen,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_ui_scale(value, window, cx);
                    }))
                }));
        let position = crate::ui::segmented(
            self,
            "sidebar-position",
            SIDEBAR_POSITIONS
                .iter()
                .map(|(value, name)| {
                    Segment::with(
                        layout_preview(*value == config::SidebarPosition::Left),
                        *name,
                    )
                })
                .collect(),
            SIDEBAR_POSITIONS
                .iter()
                .position(|(v, _)| *v == config.sidebar.position),
            true,
            |this, n, _, cx| {
                let value = SIDEBAR_POSITIONS[n].0;
                this.set_config(|c| c.sidebar.position = value, cx);
            },
            cx,
        );
        let shape = crate::ui::segmented(
            self,
            "avatar-shape",
            AVATAR_SHAPES
                .iter()
                .map(|(value, name)| Segment::with(shape_preview(*value), *name))
                .collect(),
            AVATAR_SHAPES
                .iter()
                .position(|(v, _)| *v == config.general.avatar_shape),
            true,
            |this, n, _, cx| {
                let value = AVATAR_SHAPES[n].0;
                this.set_config(|c| c.general.avatar_shape = value, cx);
            },
            cx,
        );
        let layout_group = group(
            "Layout",
            vec![
                setting_below(
                    "UI scale",
                    &if self.ui_scale_draft.is_some() {
                        format!("{:.0} %, applied when you let go", scale * 100.)
                    } else {
                        format!("{:.0} % · Ctrl+= and Ctrl+- zoom", scale * 100.)
                    },
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(10.))
                        .child(self.slider(page, SliderKind::UiScale))
                        .child(presets),
                ),
                setting_pair(
                    setting_below(
                        "Sidebar position",
                        "Which side the servers and channels are on.",
                        position,
                    ),
                    setting_below(
                        "Avatar shape",
                        "How people's pictures are cut, everywhere.",
                        shape,
                    ),
                ),
                setting_fit(
                    "Description scroll delay",
                    &format!(
                        "{} ms before a long description moves",
                        config.general.hint_scroll_delay_ms
                    ),
                    sized(220., self.slider(page, SliderKind::HintDelay)),
                ),
                self.more(
                    "appearance-layout",
                    "More layout options",
                    |cx| {
                        vec![setting_fit(
                            "Panel widths",
                            &format!(
                                "Sidebar {} px, member list {} px",
                                config.sidebar.width, config.sidebar.member_list_width
                            ),
                            crate::ui::button(
                                self,
                                "reset-widths",
                                "Reset",
                                ButtonKind::Secondary,
                                true,
                                |this, _, cx| {
                                    this.set_config(
                                        |c| {
                                            c.sidebar.width = 240;
                                            c.sidebar.member_list_width = 232;
                                        },
                                        cx,
                                    );
                                },
                                cx,
                            ),
                        )]
                    },
                    cx,
                ),
            ],
        );
        // Several accounts (#100): how each one's colour shows.
        let accounts_group = group(
            "Accounts",
            vec![
                flag!(
                    self,
                    cx,
                    "Account colours",
                    "With several accounts, a thin line in each account's colour marks its rows.",
                    general.account_colours
                ),
                self.child_flag(
                    config.general.account_colours,
                    "Account colours",
                    "Account dot on server icons",
                    "A small dot on each server says which account it is for.",
                    config.general.account_dot,
                    "general.account_dot",
                    |c: &mut ClientConfig, on: bool| c.general.account_dot = on,
                    cx,
                ),
            ],
        );
        page_body(
            "Appearance",
            None,
            vec![
                theme_group,
                text_group,
                layout_group,
                accounts_group,
                self.motion_group(page, cx),
            ],
        )
    }
}

/// The size of titles: extra px over the text, name, and the size of its "Aa".
const TITLE_SIZES: [(i32, &str, f32); 3] =
    [(2, "Small", 11.), (4, "Normal", 13.), (8, "Large", 16.)];
const SIDEBAR_POSITIONS: [(config::SidebarPosition, &str); 2] = [
    (config::SidebarPosition::Left, "Left"),
    (config::SidebarPosition::Right, "Right"),
];
const AVATAR_SHAPES: [(config::AvatarShape, &str); 2] = [
    (config::AvatarShape::Circle, "Circle"),
    (config::AvatarShape::Squircle, "Squircle"),
];

/// "Aa" at `size`, for the size of titles.
fn title_preview(size: f32) -> crate::ui::Preview {
    std::rc::Rc::new(move |color| {
        div()
            .text_size(px(size))
            .font_weight(FontWeight::MEDIUM)
            .text_color(color)
            .child("Aa")
            .into_any_element()
    })
}

/// A tiny window with its sidebar on the left or the right.
fn layout_preview(left: bool) -> crate::ui::Preview {
    std::rc::Rc::new(move |color| {
        let bar = div().w(px(5.)).h_full().bg(color);
        div()
            .flex()
            .when(!left, |d| d.justify_end())
            .w(px(18.))
            .h(px(12.))
            .rounded(px(2.))
            .border_1()
            .border_color(color)
            .overflow_hidden()
            .child(bar)
            .into_any_element()
    })
}

/// A filled picture in `shape`.
fn shape_preview(shape: config::AvatarShape) -> crate::ui::Preview {
    const SIZE: f32 = 12.;
    let radius = match shape {
        config::AvatarShape::Circle => SIZE / 2.,
        config::AvatarShape::Squircle => SIZE * 0.3,
    };
    std::rc::Rc::new(move |color| {
        div()
            .size(px(SIZE))
            .rounded(px(radius))
            .bg(color)
            .into_any_element()
    })
}
