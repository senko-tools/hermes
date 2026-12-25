//! Avatars and the presence dot on them.

use super::*;

/// How large the presence dot on an avatar `size` across is.
pub(crate) fn presence_dot_size(size: f32) -> f32 {
    (size / 3.).max(10.)
}

/// A presence dot `dot` across in a ring of `ground` (the colour around it), which its
/// cut-outs take too so they read as holes. A new status shows at once, without motion.
pub(crate) fn presence_dot(status: Status, dot: f32, ground: gpui_kit::Rgba) -> gpui_kit::Div {
    div()
        .flex_shrink_0()
        .size(px(dot))
        .rounded(px(dot / 2.))
        .border_2()
        .border_color(ground)
        .bg(theme::status(status))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .children(presence_shape(status, dot, ground))
}

/// What is cut out of a presence dot, so that a status never depends on its colour alone:
/// a bar for do-not-disturb, a crescent for idle, a ring for offline.
pub(super) fn presence_shape(
    status: Status,
    dot: f32,
    ground: gpui_kit::Rgba,
) -> Option<gpui_kit::Div> {
    let cut = move || div().bg(ground);
    let inner = dot - 4.;
    match status {
        Status::Online => None,
        Status::Dnd => Some(
            cut()
                .w(px(inner * 0.7))
                .h(px((inner * 0.25).max(1.5)))
                .rounded(px(1.)),
        ),
        Status::Offline => Some(cut().size(px(inner * 0.5)).rounded(px(inner * 0.25))),
        Status::Idle => Some(
            cut()
                .absolute()
                .top(px(-inner * 0.1))
                .left(px(-inner * 0.1))
                .size(px(inner * 0.7))
                .rounded(px(inner * 0.35)),
        ),
    }
}

impl Shell {
    /// An avatar in the chosen shape (round or a squircle): the user's picture, else a silhouette
    /// in the theme's colours (also while the picture loads).
    pub fn avatar(&self, inst: &str, user: Option<&User>, size: f32) -> AnyElement {
        let picture = user
            .and_then(|u| u.avatar.as_ref())
            .and_then(|a| self.images.avatars.get(&(inst.to_owned(), a.id)));
        if let Some(Img::Ready(picture)) = picture {
            return img(picture.shown(self.animating()))
                .flex_shrink_0()
                .size(px(size))
                .rounded(px(theme::avatar_radius(size)))
                .object_fit(gpui_kit::ObjectFit::Cover)
                .id(SharedString::from(format!(
                    "pic-{:p}",
                    Arc::as_ptr(&picture.still)
                )))
                .into_any_element();
        }
        let bot = user.is_some_and(|u| u.bot.is_some());
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(size))
            .rounded(px(theme::avatar_radius(size)))
            .overflow_hidden()
            .bg(theme::selected())
            .relative()
            .children(
                user.and_then(|u| u.avatar.as_ref())
                    .and_then(|file| self.images.profile_marker(inst, file, AVATAR_PIXELS)),
            )
            .child(crate::assets::icon(
                if bot {
                    crate::assets::ROBOT
                } else if theme::avatar_radius(size) < size / 2. {
                    crate::assets::SILHOUETTE_SQUIRCLE
                } else {
                    crate::assets::SILHOUETTE
                },
                if bot { size * 0.6 } else { size },
                theme::text_tertiary(),
            ))
            .into_any_element()
    }

    /// An avatar with the presence dot on its corner, on the sidebar's colour.
    pub fn avatar_with_status(
        &self,
        inst: &str,
        user: Option<&User>,
        size: f32,
        status: Status,
    ) -> AnyElement {
        self.avatar_with_status_on(inst, user, size, status, theme::sidebar())
    }

    /// The same on another surface: `ground` is the colour around the avatar, which the dot's
    /// ring and cut-outs take so they read as holes.
    pub fn avatar_with_status_on(
        &self,
        inst: &str,
        user: Option<&User>,
        size: f32,
        status: Status,
        ground: gpui_kit::Rgba,
    ) -> AnyElement {
        let dot = presence_dot_size(size);
        div()
            .relative()
            .flex_shrink_0()
            .size(px(size))
            .child(self.avatar(inst, user, size))
            .child(
                div()
                    .absolute()
                    .bottom(px(-1.))
                    .right(px(-1.))
                    .child(presence_dot(status, dot, ground)),
            )
            .into_any_element()
    }
}
