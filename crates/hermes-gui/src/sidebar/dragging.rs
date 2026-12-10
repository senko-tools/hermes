//! Dragging channels and categories into a new place.

use super::*;

impl Shell {
    /// Lets a row be dragged onto another of the same list, when I may move it.
    pub(super) fn with_drag(
        &self,
        element: Stateful<Div>,
        drag: Option<Item>,
        name: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        match drag {
            Some(item) => self.channel_drag(element, item, name, cx),
            None => element,
        }
    }

    /// Lets a channel list row (sidebar or space settings) be dragged. Drops go to the whole
    /// list ([`Self::channel_list_drop`]); the row tells it where it is, and shows where a
    /// channel would land next to it: an accent line on that edge, or, into a category, a
    /// tinted row. The row must be in [`Shell::sidebar_order`].
    pub(crate) fn channel_drag(
        &self,
        element: Stateful<Div>,
        item: Item,
        name: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = item.id;
        let place = match self.drop_at.get().filter(|_| cx.has_active_drag()) {
            Some(Slot::At(at, place)) if at == id => Some(place),
            _ => None,
        };
        let line = |top: bool| {
            div()
                .absolute()
                .left(px(4.))
                .right(px(4.))
                .h(px(2.))
                .rounded_full()
                .bg(theme::accent())
                .when(top, |d| d.top(px(-1.)))
                .when(!top, |d| d.bottom(px(-1.)))
        };
        let rows = self.drag_rows.clone();
        element
            .relative()
            .when(place == Some(Place::Into), |d| {
                d.bg(theme::alpha(theme::accent(), 0.14))
            })
            .children(match place {
                Some(Place::Before) => Some(line(true)),
                Some(Place::After) => Some(line(false)),
                _ => None,
            })
            .on_drag(item, move |_, _, _, cx| cx.new(|_| Ghost(name.clone())))
            .on_drag_move::<Item>(move |ev: &DragMoveEvent<Item>, _, _| {
                let b = ev.bounds;
                rows.borrow_mut()
                    .insert(id, (f32::from(b.top()), f32::from(b.bottom())));
            })
    }

    /// Lets a channel list (sidebar or space settings) take a dragged channel anywhere over
    /// it, gaps, margins and the space under the rows included: where it lands comes from the
    /// pointer's height ([`drag::slot_for`]), not from the row it is over.
    pub(crate) fn channel_list_drop(
        &self,
        element: Stateful<Div>,
        inst: InstanceId,
        space: Id,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let fits = move |dragged: &Item| {
            dragged.kind == Kind::Channel && dragged.inst == inst && dragged.space == space
        };
        let fits_drop = fits.clone();
        element
            .on_drag_move::<Item>(cx.listener(move |this, ev: &DragMoveEvent<Item>, _, cx| {
                let dragged = ev.drag(cx).clone();
                let at = ev.event.position;
                let slot = (fits(&dragged) && ev.bounds.contains(&at))
                    .then(|| this.slot_at(&dragged, f32::from(at.y)))
                    .flatten();
                if this.drop_at.replace(slot) != slot {
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |this, dragged: &Item, window, cx| {
                this.drop_at.set(None);
                if fits_drop(dragged) {
                    let y = f32::from(window.mouse_position().y);
                    match this.slot_at(dragged, y) {
                        Some(Slot::At(target, place)) => {
                            let target = Item {
                                id: target,
                                ..dragged.clone()
                            };
                            if dragged.can_drop_on(&target) {
                                this.drop_item(dragged.clone(), target, place, cx);
                            }
                        }
                        Some(Slot::End) => this.drop_at_end(dragged.clone(), cx),
                        None => {}
                    }
                }
                cx.notify();
            }))
    }

    /// Where `dragged` lands when let go at height `y` over the channel list on screen.
    pub(super) fn slot_at(&self, dragged: &Item, y: f32) -> Option<Slot> {
        let category = self
            .core
            .store()
            .instance(&dragged.inst)
            .and_then(|s| s.channel(dragged.id))
            .is_some_and(|c| c.kind == ChannelKind::Category);
        let rows: Vec<RowBox> = {
            let shapes = self.sidebar_order.borrow();
            let bounds = self.drag_rows.borrow();
            shapes
                .iter()
                .filter_map(|(id, (shape, nested))| {
                    let (top, bottom) = *bounds.get(id)?;
                    Some(RowBox {
                        id: *id,
                        shape: *shape,
                        nested: *nested,
                        top,
                        bottom,
                    })
                })
                .collect()
        };
        drag::slot_for(&rows, y, category).filter(|slot| self.slot_moves(dragged, *slot))
    }

    /// Whether letting `dragged` go at `slot` changes the order at all. A drop on itself or
    /// on an edge it already touches does nothing, so it gets no line and no request.
    pub(super) fn slot_moves(&self, dragged: &Item, slot: Slot) -> bool {
        let store = self.core.store();
        let Some(s) = store.instance(&dragged.inst) else {
            return false;
        };
        let (target, place) = match slot {
            Slot::At(target, place) => (target, place),
            Slot::End => {
                let last = view::channel_tree(s, dragged.space)
                    .into_iter()
                    .rfind(|c| c.depth == 0)
                    .map(|c| c.id);
                match last {
                    Some(last) => (last, Place::After),
                    None => return false,
                }
            }
        };
        view::channel_move_changes(s, dragged.space, dragged.id, target, place)
    }

    /// The space under a channel list: shows an accent line along its top while a dragged
    /// channel would go last there (the list itself takes the drop).
    pub(crate) fn channel_end_drop(
        &self,
        element: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let end = cx.has_active_drag() && self.drop_at.get() == Some(Slot::End);
        element.when(end, |d| d.border_t_2().border_color(theme::accent()))
    }

    /// A channel was dropped last: after the last thing at the top level, whatever it is.
    pub(super) fn drop_at_end(&mut self, dragged: Item, cx: &mut Context<Self>) {
        let last = self.core.store().instance(&dragged.inst).and_then(|s| {
            view::channel_tree(s, dragged.space)
                .into_iter()
                .rfind(|c| c.depth == 0)
                .map(|c| c.id)
        });
        let Some(last) = last.filter(|last| *last != dragged.id) else {
            return;
        };
        let target = Item {
            id: last,
            ..dragged.clone()
        };
        self.drop_item(dragged, target, Place::After, cx);
    }

    /// A channel was dropped at `place` of another: reorders the channels. The list changes
    /// at once; the server's answer only confirms it (or puts it back).
    pub fn drop_item(&mut self, dragged: Item, target: Item, place: Place, cx: &mut Context<Self>) {
        if self.refused_while_previewing(&dragged.inst, dragged.space, cx) {
            return;
        }
        let moves = {
            let store = self.core.store();
            store
                .instance(&dragged.inst)
                .map(|s| view::move_channel(s, dragged.space, dragged.id, target.id, place))
                .unwrap_or_default()
        };
        if moves.is_empty() {
            return;
        }
        let inst = dragged.inst;
        let space = dragged.space;
        let old = self.core.apply_channel_moves(&inst, &moves);
        let core = self.core.clone();
        let call_inst = inst.clone();
        self.run(
            cx,
            async move {
                let rest = core.rest(&call_inst).map_err(|e| e.to_string())?;
                rest.reorder_channels(space, &moves)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |this, result, _, cx| match result {
                Ok(_) => this.success("Channels reordered", cx),
                Err(err) => {
                    this.core.restore_channels(&inst, old);
                    this.error(err, cx);
                }
            },
        );
        cx.notify();
    }
}
