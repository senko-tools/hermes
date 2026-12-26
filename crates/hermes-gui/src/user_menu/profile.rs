//! Opening a profile card, fetching what it shows, and drawing it.

use super::*;
use crate::ui::Named as _;

impl Shell {
    /// A left click on someone (a voice row, a member, a name or picture in the chat): their
    /// profile, beside what was clicked. Their menu stays on the right click.
    pub fn open_profile(
        &mut self,
        target: &Target,
        position: gpui_kit::Point<gpui_kit::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Target::Member(inst, space, user) = target.clone() else {
            return;
        };
        if self.dismissed_by_this_press(&crate::modal::PopupKey::Profile(inst.clone(), user)) {
            return;
        }
        let mut at = self.popup_from(position);
        // Clicked inside a bordered bar (my own user panel): the card goes beside the whole
        // bar, not over its other buttons.
        if let Some(mut bar) = self.bar_around(at.trigger) {
            // The bar sits on the window's bottom edge: the card's bottom keeps the same gap
            // from that edge as its side keeps from the bar.
            let gap = crate::modal::hug_gap(crate::theme::scale());
            let below = (self.viewport.height - bar.bottom()).max(gpui_kit::px(0.));
            let lift = (gap - below).max(gpui_kit::px(0.)).min(bar.size.height);
            bar.size.height -= lift;
            at.trigger = bar;
        }
        self.show_profile(inst, space, user, at, cx);
    }

    pub(super) fn show_profile(
        &mut self,
        inst: InstanceId,
        space: Option<Id>,
        user: Id,
        at: crate::modal::PopupFrom,
        cx: &mut Context<Self>,
    ) {
        self.cancel_closing("profile-card-in");
        self.profile = Some(ProfileCard {
            inst,
            space,
            user,
            at,
            last_online: None,
            bio: None,
            field: None,
            parts: Default::default(),
        });
        self.fetch_last_online(cx);
        cx.notify();
    }

    /// My own profile card on `inst`, beside `at`. What on it is mine to change changes where
    /// it shows. It shows at once from what the store has; the "About me" comes in the
    /// background.
    pub fn open_my_profile(
        &mut self,
        inst: InstanceId,
        at: crate::modal::PopupFrom,
        cx: &mut Context<Self>,
    ) {
        let me = self.core.store().instance(&inst).and_then(|s| s.me_id());
        let Some(me) = me else { return };
        self.show_profile(inst, None, me, at, cx);
    }

    /// Asks the server when the person on the open profile card was last online and what their
    /// "About me" says, unless it was asked within [`PROFILE_FRESH`] or is being asked already.
    pub(super) fn fetch_last_online(&mut self, cx: &mut Context<Self>) {
        let Some(card) = &mut self.profile else {
            return;
        };
        let (inst, user) = (card.inst.clone(), card.user);
        let key = (inst.clone(), user);
        match self.profile_cache.get(&key) {
            Some(FetchedProfile::Ready {
                at,
                last_online,
                bio,
            }) if at.elapsed() < PROFILE_FRESH => {
                card.last_online = *last_online;
                card.bio.clone_from(bio);
                return;
            }
            // The answer fills the card when it comes.
            Some(FetchedProfile::Loading) => return,
            _ => {}
        }
        let Ok(rest) = self.core.rest(&inst) else {
            return;
        };
        self.profile_cache
            .insert(key.clone(), FetchedProfile::Loading);
        self.run(
            cx,
            async move { rest.user(user).await },
            move |this, result, _, cx| match result {
                Ok(profile) => {
                    // Kept only if nothing changed meanwhile (the entry was not dropped).
                    if let Some(entry @ FetchedProfile::Loading) = this.profile_cache.get_mut(&key)
                    {
                        *entry = FetchedProfile::Ready {
                            at: std::time::Instant::now(),
                            last_online: profile.last_online_at,
                            bio: profile.bio.clone(),
                        };
                    }
                    if let Some(card) = this
                        .profile
                        .as_mut()
                        .filter(|c| c.user == user && c.inst == key.0)
                    {
                        card.last_online = profile.last_online_at;
                        card.bio = profile.bio;
                        cx.notify();
                    }
                }
                Err(err) => {
                    if matches!(this.profile_cache.get(&key), Some(FetchedProfile::Loading)) {
                        this.profile_cache.remove(&key);
                    }
                    tracing::debug!("could not fetch {user}'s profile: {err}");
                }
            },
        );
    }

    /// The profile card: a band in their top role's colour, their picture over it, names and
    /// status, and when they joined this server, where they talk, and their roles. On my own
    /// card the same things can be changed where they are: the banner, the picture and the
    /// presence dot open a menu, and the name, status and "About me" turn into inputs that look
    /// like them. Under the pointer only a small pencil says so.
    pub fn render_profile(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let card = self.profile.as_ref()?;
        // A picture being cropped for it: the card waits under the crop dialog.
        if self.crop.is_some() {
            return None;
        }
        let (f, pictures) = self.profile_facts(card)?;

        let handle_row = self.profile_handle_row(f.handle.clone(), cx);
        let details = self.profile_details(&f, card.bio.clone().filter(|b| !b.is_empty()), cx);
        let buttons = self.profile_buttons(&f, cx);
        let parts = card.parts.clone();
        let banner_box =
            self.profile_banner(&f, pictures.banner, pictures.banner_marker, &parts, cx);
        let avatar_box = self.profile_avatar(&f, pictures.avatar, &parts, cx);
        let name_line = self.profile_name_line(&f, cx);
        let status = self.profile_status(&f, cx);

        Some(crate::modal::popup(
            "profile-card-in",
            card.at,
            CARD_WIDTH,
            self.viewport,
            crate::modal::popup_card("profile-card", CARD_WIDTH)
                .aria_label(f.in_words(card.bio.as_deref()))
                .relative()
                .overflow_hidden()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    // A menu of the card is open: that press closes the menu, not the card.
                    if this.menu.is_some() && !crate::modal::closing("menu") {
                        return;
                    }
                    this.save_profile_field(cx);
                    if let Some(card) = &this.profile
                        && !crate::modal::closing("profile-card-in")
                    {
                        let key = crate::modal::PopupKey::Profile(card.inst.clone(), card.user);
                        this.note_dismissed(key);
                    }
                    this.close_later("profile-card-in", |s| s.profile = None, cx);
                    cx.notify();
                }))
                // gpui clips to the card's box, not its rounded corners: the band rounds its own
                // (the card's radius less its border).
                .child(banner_box)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .px(px(16.))
                        .pb(px(16.))
                        // The picture sits over the band's lower edge.
                        .child(div().mt(px(-44.)).p(px(4.)).self_start().child(avatar_box))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(name_line)
                                .children(handle_row),
                        )
                        .children(status)
                        .when(!details.is_empty(), |d| {
                            d.child(div().h(px(1.)).bg(theme::border()))
                                .children(details)
                        })
                        .children(buttons),
                ),
        ))
    }

    /// What the open card shows about its person, read from the store (which is let go before
    /// any of it is drawn), and their pictures.
    fn profile_facts(&self, card: &ProfileCard) -> Option<(ProfileFacts, ProfilePictures)> {
        let (inst, user) = (card.inst.clone(), card.user);
        let store = self.core.store();
        let s = store.instance(&inst)?;
        let found = s.user(user);
        let name = s.display_name(card.space, user);
        let handle = found.map(|u| u.handle());
        let status = found
            .and_then(|u| u.status_text.clone())
            .filter(|t| !t.is_empty());
        let mine = s.me_id() == Some(user);
        let bot_of = found.and_then(|u| u.bot).map(|owner| {
            let known = s.bot(user).map(|b| &b.owner).or_else(|| s.user(owner));
            known.map_or_else(|| "someone here".to_owned(), |u| u.handle())
        });
        let here = card.space.and_then(|space| s.space_bots.get(&space));
        let reads = here
            .and_then(|bots| bots.iter().find(|b| b.bot.user.id == user))
            .and_then(|bot| crate::form::reads_line(s, bot));
        let with_bio = s.has_feature(hermes_client_core::proto::compat::features::BIO);
        let editing = card.field.as_ref().map(|f| (f.field, f.input.clone()));
        let member = card
            .space
            .and_then(|space| s.spaces.get(&space))
            .and_then(|state| Some((state, state.members.get(&user)?)));
        let joined =
            member.map(|(_, m)| hermes_client_core::time::short_date(m.joined_at, self.utc_offset));
        let roles: Vec<(String, Option<gpui_kit::Rgba>)> = member
            .map(|(state, member)| {
                let mut roles: Vec<_> = state
                    .roles
                    .iter()
                    .filter(|r| member.role_ids.contains(&r.id))
                    .collect();
                roles.sort_by_key(|r| std::cmp::Reverse(r.position));
                roles
                    .into_iter()
                    .map(|r| (r.name.clone(), r.color.map(theme::rgb_u32)))
                    .collect()
            })
            .unwrap_or_default();
        let band = roles
            .iter()
            .find_map(|(_, color)| *color)
            .unwrap_or_else(theme::accent);
        let presence = s.status(user);
        let looks_online = matches!(presence, Status::Online | Status::Dnd);
        let timed_out = card
            .space
            .and_then(|space| view::timed_out(s, space, user, hermes_client_core::now_ms()))
            .map(|until| self.day_and_time(until));
        let last_online = if looks_online {
            Some("Online now".to_owned())
        } else {
            card.last_online.map(|at| {
                hermes_client_core::time::ago(hermes_client_core::now_ms(), at, self.utc_offset)
            })
        };
        let in_voice = s.voice_states.get(&user).and_then(|v| {
            let channel = s.channel(v.channel_id)?;
            let place = s
                .space_of(v.channel_id)
                .and_then(|space| s.spaces.get(&space))
                .map(|st| st.space.name.clone());
            let name = channel.name.clone().unwrap_or_default();
            Some(match place {
                Some(place) => format!("{name} in {place}"),
                None => name,
            })
        });
        // My own picture carries a presence dot of its own, which opens the status menu.
        let avatar = if mine {
            self.avatar(&inst, found, CARD_AVATAR)
        } else {
            self.avatar_with_status(&inst, found, CARD_AVATAR, presence)
        };
        let banner_marker = found.and_then(|u| u.banner.as_ref()).and_then(|file| {
            self.images
                .profile_marker(&inst, file, crate::images::BANNER_PIXELS)
        });
        let banner = self.banner_picture(&inst, found);
        drop(store);
        let facts = ProfileFacts {
            inst,
            user,
            name,
            handle,
            status,
            mine,
            bot_of,
            reads,
            with_bio,
            editing,
            joined,
            roles,
            band,
            presence,
            last_online,
            timed_out,
            in_voice,
        };
        let pictures = ProfilePictures {
            avatar,
            banner_marker,
            banner,
        };
        Some((facts, pictures))
    }

    /// Their handle under the name. Only the name and the copy icon copy it, not the empty rest
    /// of the line.
    fn profile_handle_row(
        &self,
        handle: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::Stateful<gpui_kit::Div>> {
        let handle_hot = self.is_hovered("profile-handle");
        handle.map(|h| {
            let copied = h.clone();
            div()
                .id("profile-handle")
                .named(gpui_kit::Role::Button, "Copy the name")
                .map(|d| crate::ui::quiet_tab_stop(d, self, &"profile-handle".into(), cx))
                .self_start()
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .text_color(theme::text_tertiary())
                .on_hover(self.track_hover("profile-handle", cx))
                .child(crate::ui::tint(
                    div().child(h),
                    "profile-handle-text",
                    handle_hot,
                    theme::text_tertiary(),
                    theme::accent(),
                ))
                .child(crate::ui::tint(
                    crate::assets::icon(crate::assets::COPY, 12., theme::text_tertiary()),
                    "profile-handle-icon",
                    handle_hot,
                    theme::text_tertiary(),
                    theme::accent(),
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.copy(copied.clone(), "Name", cx);
                }))
        })
    }

    /// The sections under the line: "About me" (to add or change on my card), member since,
    /// my note, last online, in voice, and their roles.
    fn profile_details(
        &self,
        f: &ProfileFacts,
        bio: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut details: Vec<AnyElement> = Vec::new();
        if f.mine && f.with_bio {
            let about = |text: AnyElement| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(section("About me"))
                    .child(text)
                    .into_any_element()
            };
            details.push(match (f.editing_of(ProfileField::Bio), bio) {
                (Some(input), _) => about(field_input(&input, theme::secondary_size(), false)),
                (None, Some(bio)) => about(self.editable_text(
                    ProfileField::Bio,
                    div().whitespace_normal().child(bio).into_any_element(),
                    true,
                    cx,
                )),
                (None, None) => self.add_link(ProfileField::Bio, "Add about me", cx),
            });
        } else if let Some(bio) = bio {
            details.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(section("About me"))
                    .child(div().whitespace_normal().child(bio))
                    .into_any_element(),
            );
        }
        let plain = [
            ("Bot of", f.bot_of.clone()),
            ("Reads", f.reads.clone()),
            ("Member since", f.joined.clone()),
            ("Your note", self.core.note(&f.inst, f.user)),
            ("Last online", f.last_online.clone()),
            ("Timed out until", f.timed_out.clone()),
        ];
        for (title, text) in plain {
            if let Some(text) = text {
                details.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(section(title))
                        .child(text)
                        .into_any_element(),
                );
            }
        }
        if let Some(place) = f.in_voice.clone() {
            details.push(self.profile_in_voice(f, place));
        }
        if !f.roles.is_empty() {
            details.push(profile_roles(f.roles.clone()));
        }
        details
    }

    /// "In voice": where they talk, beside a speaker that swells while they do.
    fn profile_in_voice(&self, f: &ProfileFacts, place: String) -> AnyElement {
        let speaking = self.core.is_speaking(&f.inst, f.user);
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(section("In voice"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    // The speaker swells while they talk.
                    .child(
                        crate::assets::icon(crate::assets::VOLUME, 14., theme::speaking())
                            .with_spring(
                                "profile-speaking",
                                gpui_kit::SpringAnimation::new(crate::theme::paced(
                                    theme::SPRING_TOGGLE,
                                ))
                                .to(speaking),
                                |d, phase| {
                                    let pop = 1. + 0.2 * phase.0.clamp(0., 1.2);
                                    d.with_transformation(gpui_kit::Transformation::scale(
                                        gpui_kit::size(pop, pop),
                                    ))
                                },
                            ),
                    )
                    .child(div().min_w_0().truncate().child(place)),
            )
            .into_any_element()
    }

    /// The buttons at the bottom of someone else's card: Message, and Volume while they are in
    /// voice.
    fn profile_buttons(&self, f: &ProfileFacts, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let user = f.user;
        let message_inst = f.inst.clone();
        let volume_inst = f.inst.clone();
        (!f.mine).then(|| {
            div()
                .flex()
                .gap(px(8.))
                .child(
                    div().flex_1().child(
                        crate::ui::Button::new("profile-message", SharedString::from("Message"))
                            .primary()
                            .full_width()
                            .on_click(move |this, window, cx| {
                                this.close_later("profile-card-in", |s| s.profile = None, cx);
                                this.run_action(
                                    Target::Member(message_inst.clone(), None, user),
                                    Action::SendMessage,
                                    window,
                                    cx,
                                );
                            })
                            .render(self, cx),
                    ),
                )
                .when(f.in_voice.is_some(), |d| {
                    d.child(
                        crate::ui::Button::new("profile-volume", "Volume…")
                            .on_click(move |this, window, cx| {
                                this.close_later("profile-card-in", |s| s.profile = None, cx);
                                let at = this.popup_from(window.mouse_position());
                                this.open_volume_menu(volume_inst.clone(), user, at, window, cx);
                            })
                            .render(self, cx),
                    )
                })
        })
    }

    /// The banner at the top, or a band in their top role's colour. On my card a click opens its
    /// menu, with a shade and a pencil under the pointer.
    fn profile_banner(
        &self,
        f: &ProfileFacts,
        banner: Option<std::sync::Arc<gpui_kit::RenderImage>>,
        banner_marker: Option<AnyElement>,
        parts: &ProfileParts,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        // A banner is 5:2 across the card; without one, a shorter band of colour.
        let banner_height = if banner.is_some() {
            (CARD_WIDTH - 2.) * 0.4
        } else {
            64.
        };
        div()
            .id("profile-banner-box")
            .children(banner_marker)
            .relative()
            .h(px(banner_height))
            .rounded_t(px(9.))
            .overflow_hidden()
            // Not under a banner: each layer fades on its own, so a band there would show
            // through the banner while the card goes.
            .when(banner.is_none(), |d| {
                d.bg(theme::mix(theme::sidebar(), f.band, 0.75))
            })
            .children(banner.map(|picture| {
                gpui_kit::img(picture)
                    .size_full()
                    .rounded_t(px(9.))
                    .object_fit(gpui_kit::ObjectFit::Cover)
                    .id("profile-banner")
            }))
            .when(f.mine, |d| {
                let hot = self.is_hovered("profile-banner-edit");
                d.cursor_pointer()
                    .on_hover(self.track_hover("profile-banner-edit", cx))
                    .child(note_part(parts.clone(), ProfilePart::Banner))
                    // A shade and a pencil in the corner, under the pointer only.
                    .child(crate::ui::fade_on(
                        div().absolute().inset_0().bg(HOVER_SHADE),
                        "profile-banner-shade",
                        hot,
                    ))
                    .child(
                        div()
                            .absolute()
                            .top(px(8.))
                            .right(px(8.))
                            .child(pencil_badge("profile-banner-pencil", hot)),
                    )
                    .on_click(
                        cx.listener(|this, event: &gpui_kit::ClickEvent, window, cx| {
                            this.open_part_menu(ProfilePart::Banner, event.position(), window, cx);
                        }),
                    )
            })
    }

    /// Their picture, over the banner's lower edge. On my card it opens its menu, and my
    /// presence dot sits over its corner (see [`Self::profile_presence_dot`]).
    fn profile_avatar(
        &self,
        f: &ProfileFacts,
        avatar: AnyElement,
        parts: &ProfileParts,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        // The picture alone, with no ground of its own: a transparent one shows the banner.
        let avatar_box = div()
            .id("profile-avatar-box")
            .relative()
            .size(px(CARD_AVATAR))
            .child(avatar)
            .when(f.mine, |d| {
                // Over the banner: the picture alone takes the pointer there, not the banner too.
                let hot = self.is_hovered("profile-avatar-edit");
                d.occlude()
                    .cursor_pointer()
                    .on_hover(self.track_hover("profile-avatar-edit", cx))
                    .child(note_part(parts.clone(), ProfilePart::Avatar))
                    // On the picture's corner, half over the banner.
                    .child(
                        div()
                            .absolute()
                            .top(px(0.))
                            .right(px(0.))
                            .child(pencil_badge("profile-avatar-pencil", hot)),
                    )
                    .on_click(
                        cx.listener(|this, event: &gpui_kit::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_part_menu(ProfilePart::Avatar, event.position(), window, cx);
                        }),
                    )
            });
        let presence_dot = f
            .mine
            .then(|| self.profile_presence_dot(f.presence, parts, cx));
        div()
            .relative()
            .size(px(CARD_AVATAR))
            .child(avatar_box)
            .children(presence_dot)
    }

    /// My presence dot: it darkens under the pointer, with a pencil in it, and opens the status
    /// menu. It sits over the picture's corner but is not part of it.
    fn profile_presence_dot(
        &self,
        presence: Status,
        parts: &ProfileParts,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let dot = crate::images::presence_dot_size(CARD_AVATAR);
        let hot = self.is_hovered("profile-presence");
        div()
            .id("profile-presence")
            .named(gpui_kit::Role::Button, "Change your status")
            .map(|d| crate::ui::quiet_tab_stop(d, self, &"profile-presence".into(), cx))
            .occlude()
            .absolute()
            .bottom(px(-1.))
            .right(px(-1.))
            .size(px(dot))
            .on_hover(self.track_hover("profile-presence", cx))
            .cursor_pointer()
            .child(crate::images::presence_dot(presence, dot, theme::sidebar()))
            .child(crate::ui::fade_on(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(px(2.))
                    .right(px(2.))
                    .bottom(px(2.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme::mix(theme::status(presence), BLACK, 0.3))
                    .child(crate::assets::icon(crate::assets::PENCIL, 11., WHITE)),
                "profile-presence-pencil",
                hot,
            ))
            .child(note_part(parts.clone(), ProfilePart::Presence))
            .on_click(
                cx.listener(|this, event: &gpui_kit::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_part_menu(ProfilePart::Presence, event.position(), window, cx);
                }),
            )
    }

    /// The name, one line tall whether it shows or is being changed. On my card, a link to add a
    /// status sits at the end of it while I have none.
    fn profile_name_line(&self, f: &ProfileFacts, cx: &mut Context<Self>) -> gpui_kit::Div {
        let name_text = div()
            .text_size(theme::heading_size())
            .font_weight(FontWeight::BOLD)
            .child(f.name.clone())
            .into_any_element();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .map(|d| match f.editing_of(ProfileField::Name) {
                Some(input) => d.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::BOLD)
                        .child(field_input(&input, theme::heading_size(), true)),
                ),
                None if f.mine => {
                    d.child(div().flex_1().min_w_0().flex().child(self.editable_text(
                        ProfileField::Name,
                        name_text,
                        false,
                        cx,
                    )))
                }
                None if f.bot_of.is_some() => d
                    .child(div().min_w_0().child(name_text))
                    .child(crate::ui::tag("BOT")),
                None => d.child(div().flex_1().min_w_0().child(name_text)),
            })
            .when(
                f.mine && f.status.is_none() && f.editing_of(ProfileField::Status).is_none(),
                |d| d.child(self.add_link(ProfileField::Status, "Add status text", cx)),
            )
    }

    /// Their status text in a bubble, or its input while I change mine.
    fn profile_status(&self, f: &ProfileFacts, cx: &mut Context<Self>) -> Option<AnyElement> {
        let status_bubble = |content: AnyElement| {
            div()
                .px(px(10.))
                .py(px(6.))
                .rounded(theme::row_radius())
                .bg(theme::raised())
                .text_color(theme::text_secondary())
                .child(content)
                .into_any_element()
        };
        match (f.editing_of(ProfileField::Status), f.status.clone()) {
            (Some(input), _) => Some(status_bubble(field_input(
                &input,
                theme::secondary_size(),
                false,
            ))),
            (None, Some(text)) if f.mine => Some(status_bubble(self.editable_text(
                ProfileField::Status,
                div().whitespace_normal().child(text).into_any_element(),
                true,
                cx,
            ))),
            (None, Some(text)) => Some(status_bubble(text.into_any_element())),
            (None, None) => None,
        }
    }
}

/// Where my banner, picture and presence dot are on screen (see `ProfileCard::parts`).
type ProfileParts = Rc<RefCell<HashMap<ProfilePart, Bounds<Pixels>>>>;

/// What a profile card shows about its person, read from the store.
struct ProfileFacts {
    inst: InstanceId,
    user: Id,
    name: String,
    handle: Option<String>,
    status: Option<String>,
    mine: bool,
    /// For a bot: whose it is.
    bot_of: Option<String>,
    /// The channels it reads in this server, of those I see.
    reads: Option<String>,
    with_bio: bool,
    /// The field of my card being changed, and its input.
    editing: Option<(ProfileField, FieldInput)>,
    joined: Option<String>,
    roles: Vec<(String, Option<gpui_kit::Rgba>)>,
    /// The band's colour: their top role's that has one.
    band: gpui_kit::Rgba,
    presence: Status,
    last_online: Option<String>,
    timed_out: Option<String>,
    in_voice: Option<String>,
}

impl ProfileFacts {
    /// The card in words, for a screen reader: said when it opens.
    fn in_words(&self, bio: Option<&str>) -> String {
        let roles: Vec<&str> = self.roles.iter().map(|(name, _)| name.as_str()).collect();
        let roles = (!roles.is_empty()).then(|| roles.join(", "));
        let mut words = format!(
            "Profile of {}, {}",
            self.name,
            crate::friends::status_text(self.presence)
        );
        for (title, text) in [
            ("Bot of", self.bot_of.as_deref()),
            ("Status", self.status.as_deref()),
            ("About", bio.filter(|b| !b.is_empty())),
            ("Reads", self.reads.as_deref()),
            ("Member since", self.joined.as_deref()),
            ("Last online", self.last_online.as_deref()),
            ("Timed out until", self.timed_out.as_deref()),
            ("In voice", self.in_voice.as_deref()),
            ("Roles", roles.as_deref()),
        ] {
            if let Some(text) = text {
                words.push_str(&format!(". {title}: {text}"));
            }
        }
        words
    }

    /// The input of `field`, while it is the one being changed.
    fn editing_of(&self, field: ProfileField) -> Option<FieldInput> {
        self.editing
            .clone()
            .filter(|(f, _)| *f == field)
            .map(|(_, input)| input)
    }
}

/// The pictures of a profile card, drawn while the store was read.
struct ProfilePictures {
    avatar: AnyElement,
    banner_marker: Option<AnyElement>,
    banner: Option<std::sync::Arc<gpui_kit::RenderImage>>,
}

/// A section's small title on the card.
fn section(title: &'static str) -> gpui_kit::Div {
    div()
        .text_size(theme::caption_size())
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text_tertiary())
        .child(title.to_uppercase())
}

/// "Roles": a chip for each of their roles, with its colour.
fn profile_roles(roles: Vec<(String, Option<gpui_kit::Rgba>)>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(section("Roles"))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .children(roles.into_iter().map(|(role, color)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(theme::radius_small())
                        .bg(theme::raised())
                        .text_size(theme::caption_size())
                        .child(
                            div()
                                .size(px(8.))
                                .rounded(theme::radius_small())
                                .bg(color.unwrap_or_else(theme::text_secondary)),
                        )
                        .child(role)
                })),
        )
        .into_any_element()
}
