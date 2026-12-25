//! A small word beside a name: "BOT", "webhook".

use super::*;

pub fn tag(text: &'static str) -> gpui_kit::Div {
    div()
        .flex_shrink_0()
        .px(px(4.))
        .rounded(theme::radius_small())
        .bg(theme::selected())
        .text_size(theme::caption_size())
        .text_color(theme::text_secondary())
        .child(text)
}
