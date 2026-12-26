//! Panels: a plugin says what is in one, Hermes draws it with its own controls.

use super::*;
use crate::modal::{dialog_closed_outside, heading};
use crate::theme::{self, px};
use gpui_kit::component::input::InputEvent;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, FontWeight, div};
use hermes_plugins::protocol::TextStyle;

pub const PANEL: &str = "plugin-panel";

impl Shell {
    /// Every panel: plugin, panel and title.
    pub(crate) fn plugin_panels(&self) -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> = self
            .plugins
            .live
            .iter()
            .flat_map(|(id, live)| {
                live.panels
                    .iter()
                    .map(|(p, state)| (id.clone(), p.clone(), state.title.clone()))
            })
            .collect();
        out.sort_by(|a, b| a.2.cmp(&b.2));
        out
    }

    pub(crate) fn open_plugin_panel(
        &mut self,
        id: String,
        panel: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_closing(PANEL);
        self.plugins.inputs.clear();
        self.plugins.panel = Some((id, panel));
        self.panel_inputs(window, cx);
        cx.notify();
    }

    pub(crate) fn plugin_panel_open(&self) -> bool {
        self.plugins.panel.is_some()
    }

    pub(crate) fn close_plugin_panel(&mut self, cx: &mut Context<Self>) {
        self.close_later(
            PANEL,
            |s| {
                s.plugins.panel = None;
                s.plugins.inputs.clear();
            },
            cx,
        );
    }

    fn shown_panel(&self) -> Option<(&String, &String, &PanelState)> {
        let (id, panel) = self.plugins.panel.as_ref()?;
        let live = self.plugins.live.get(id)?;
        let (_, state) = live.panels.iter().find(|(p, _)| p == panel)?;
        Some((id, panel, state))
    }

    /// The boxes to type in of the open panel: made once, so that drawing the panel again does
    /// not take away what is being typed.
    pub(super) fn panel_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        fn collect(node: &Node, out: &mut Vec<(String, String, String)>) {
            match node {
                Node::Input {
                    id,
                    value,
                    placeholder,
                } => out.push((id.clone(), value.clone(), placeholder.clone())),
                Node::Row { children } | Node::Column { children } => {
                    children.iter().for_each(|c| collect(c, out));
                }
                _ => {}
            }
        }
        let Some((plugin, panel, state)) = self.shown_panel() else {
            return;
        };
        let mut wanted = Vec::new();
        if let Some(content) = &state.content {
            collect(content, &mut wanted);
        }
        let (plugin, panel) = (plugin.clone(), panel.clone());
        self.plugins
            .inputs
            .retain(|id, _| wanted.iter().any(|(w, ..)| w == id));
        for (id, value, placeholder) in wanted {
            if self.plugins.inputs.contains_key(&id) {
                continue;
            }
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            });
            let (plugin, panel, part) = (plugin.clone(), panel.clone(), id.clone());
            let events = cx.subscribe(&input, move |this, input, event, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let value = input.read(cx).value().to_string();
                    this.plugin_action(&plugin, &panel, &part, value.into(), cx);
                }
            });
            self.plugins.inputs.insert(id, (input, events));
        }
    }

    fn draw_node(
        &self,
        plugin: &str,
        panel: &str,
        node: &Node,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let act = |part: &str, value: Value| {
            let (plugin, panel, part) = (plugin.to_owned(), panel.to_owned(), part.to_owned());
            move |this: &mut Shell, _: &mut Window, cx: &mut Context<Shell>| {
                this.plugin_action(&plugin, &panel, &part, value.clone(), cx);
            }
        };
        match node {
            Node::Text { text, style } => {
                let line = div().min_w_0().child(text.clone());
                match style {
                    TextStyle::Normal => line.text_size(theme::body_size()),
                    TextStyle::Title => line
                        .text_size(theme::body_size())
                        .font_weight(FontWeight::SEMIBOLD),
                    TextStyle::Muted => line
                        .text_size(theme::secondary_size())
                        .text_color(theme::text_tertiary()),
                    TextStyle::Code => line
                        .text_size(theme::secondary_size())
                        .font_family(theme::mono_font()),
                }
                .into_any_element()
            }
            Node::Button { id, label, primary } => {
                let button = crate::ui::Button::new(format!("plugin-{id}"), label.clone())
                    .on_click(act(id, Value::Null));
                match primary {
                    true => button.primary(),
                    false => button,
                }
                .render(self, cx)
                .into_any_element()
            }
            Node::Switch { id, label, on } => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    crate::ui::switch(
                        self,
                        format!("plugin-{id}"),
                        *on,
                        true,
                        act(id, Value::Bool(!on)),
                        cx,
                    )
                    .aria_label(label.clone()),
                )
                .child(div().text_size(theme::body_size()).child(label.clone()))
                .into_any_element(),
            Node::Input { id, .. } => match self.plugins.inputs.get(id) {
                Some((input, _)) => div()
                    .w_full()
                    .child(crate::ui::TextField::new(input).render(self, cx))
                    .into_any_element(),
                None => div().into_any_element(),
            },
            Node::Progress { value } => div()
                .w_full()
                .h(px(6.))
                .rounded_full()
                .overflow_hidden()
                .bg(theme::hover())
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(theme::accent())
                        .w(gpui_kit::relative(value.clamp(0., 1.))),
                )
                .into_any_element(),
            Node::Divider => div()
                .w_full()
                .h(px(1.))
                .flex_shrink_0()
                .bg(theme::border())
                .into_any_element(),
            Node::Row { children } => {
                let children: Vec<_> = children
                    .iter()
                    .map(|c| self.draw_node(plugin, panel, c, cx))
                    .collect();
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .children(children)
                    .into_any_element()
            }
            Node::Column { children } => {
                let children: Vec<_> = children
                    .iter()
                    .map(|c| self.draw_node(plugin, panel, c, cx))
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(10.))
                    .children(children)
                    .into_any_element()
            }
        }
    }

    pub(crate) fn render_plugin_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (plugin, panel, state) = self.shown_panel()?;
        let content = state
            .content
            .as_ref()
            .map(|c| self.draw_node(plugin, panel, c, cx));
        // Whose it is, always: a panel can't pass for one of Hermes' own dialogs.
        let from = div()
            .text_size(theme::caption_size())
            .text_color(theme::text_tertiary())
            .child(format!("Plugin: {}", self.plugin_name(plugin)));
        Some(dialog_closed_outside(
            PANEL,
            420.,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(heading(state.title.clone()))
                        .child(from),
                )
                .children(content),
            Box::new(cx.listener(|this, _, _, cx| this.close_plugin_panel(cx))),
        ))
    }
}
