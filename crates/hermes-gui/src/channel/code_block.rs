//! Fenced code blocks in messages. Each has a copy button in its top-right corner (#63) that
//! stays in sight while a tall block scrolls by. A long block stops growing at about 20 lines and
//! a wide one keeps its lines unwrapped; both then scroll inside themselves (#65).
//!
//! The wheel never gets caught by a block on its way through the chat: up and down, a block cut
//! short scrolls only when a new turn of the wheel starts over it while the chat is still and the
//! block can move that way ([`wheel_taker`]). Sideways needs Shift. The scrollbars can
//! always be dragged or clicked.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{
    AvailableSpace, Bounds, DispatchPhase, Element, GlobalElementId, InspectorElementId, LayoutId,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Position, ScrollDelta,
    ScrollEvent, Size, Style, StyledText,
};

use super::*;
use crate::ui;

/// A block shows about this many lines before it scrolls...
const MAX_LINES: f32 = 20.;
/// ...or this share of the message list's height, whichever is smaller.
const MAX_SHARE: f32 = 0.4;
/// A capped block still shows at least this many lines.
const MIN_LINES: f32 = 3.;
/// The space around the code. The horizontal scrollbar lies in the bottom one.
const PAD: f32 = 8.;
/// The vertical scrollbar's width, which takes the mouse; the thumb drawn in it is thinner.
const BAR: f32 = 10.;
const THUMB: f32 = 4.;
/// The shortest a thumb gets.
const MIN_THUMB: f32 = 24.;
/// The pixels of one wheel line, as the chat counts it.
const LINE: f32 = 20.;
/// How far the corner buttons keep from the block's edges (and the chat's top).
const INSET: f32 = 2.;
/// How tall the corner buttons are, with their inset: a block's header row when it needs one.
const HEADER: f32 = 32.;
/// The fade over the bottom edge of a block cut short.
const FADE: f32 = 24.;
/// How visible the corner buttons are while the block is not under the pointer.
const FAINT: f32 = 0.35;
/// Wheel events this close together are one turn of the wheel; the chat scrolled this recently
/// is still scrolling.
const GESTURE: Duration = Duration::from_millis(400);

/// A block: its message and its place among the message's blocks.
pub type CodeKey = (Id, usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

/// How a block was laid out when it was painted last.
#[derive(Debug, Clone, Copy, Default)]
struct Laid {
    /// The visible part.
    viewport: Bounds<Pixels>,
    /// The code itself, without the space around it.
    text: Size<Pixels>,
    line_height: f32,
    /// The first line reaches under the corner buttons, so they get a row of their own.
    header_row: bool,
    /// The corner buttons' size.
    corner: Size<Pixels>,
}

/// What a block's scrollbars work from, noted while drawing it.
#[derive(Debug, Clone, Copy, Default)]
struct Geometry {
    view: Size<f32>,
    content: Size<f32>,
    capped: bool,
    wide: bool,
}

/// A press on a scrollbar: on its thumb (dragging it, `grab` pixels from the thumb's start), or
/// on its track (it jumps there when let go).
#[derive(Debug, Clone, Copy)]
struct Press {
    key: CodeKey,
    axis: Axis,
    grab: Option<f32>,
}

/// What a turn of the wheel scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taker {
    Chat,
    Block(CodeKey),
}

#[derive(Default)]
pub struct CodeBlocks {
    /// How far each block is scrolled, sideways and down.
    offsets: HashMap<CodeKey, (f32, f32)>,
    /// Blocks shown whole by their "Show all" button, until they leave the screen.
    expanded: HashSet<CodeKey>,
    laid: Rc<RefCell<HashMap<CodeKey, Laid>>>,
    geometry: RefCell<HashMap<CodeKey, Geometry>>,
    /// The blocks drawn since the last frame started.
    drawn: RefCell<HashSet<CodeKey>>,
    press: Option<Press>,
    /// The line height of the last block painted: a new block's height before it is painted.
    line_height: Rc<Cell<f32>>,
    /// The last wheel event over a block, and what it scrolled.
    wheel: Option<(Instant, Taker)>,
    /// When a chat last scrolled.
    chat_scrolled: Option<Instant>,
}

/// What a wheel event over the block `key` scrolls (up and down). A turn of the wheel keeps
/// scrolling what it started on, so a chat scrolled past a block never gets caught by it, and a
/// block scrolled to its end doesn't hand the rest to the chat. A new turn scrolls the block
/// only while the chat is still, and only if the block can move that way (`can_scroll`).
fn wheel_taker(
    last: Option<(Instant, Taker)>,
    chat_scrolled: Option<Instant>,
    now: Instant,
    key: CodeKey,
    can_scroll: bool,
) -> Taker {
    let recent = |at: Instant| now.saturating_duration_since(at) < GESTURE;
    if let Some((at, taker)) = last
        && recent(at)
    {
        return if taker == Taker::Block(key) {
            taker
        } else {
            Taker::Chat
        };
    }
    if chat_scrolled.is_some_and(recent) || !can_scroll {
        Taker::Chat
    } else {
        Taker::Block(key)
    }
}

/// Where the corner buttons' top goes: `inset` below the block's top, or below the top of the
/// chat's visible part (`area_top`) while the block's top is scrolled out of it, but never
/// past the block's bottom.
fn corner_top(
    block_top: f32,
    block_bottom: f32,
    area_top: Option<f32>,
    height: f32,
    inset: f32,
) -> f32 {
    let visible = area_top.map_or(block_top, |a| a.max(block_top));
    (visible + inset)
        .min(block_bottom - inset - height)
        .max(block_top + inset)
}

/// A scrollbar's thumb on a `track` long track, for a `view` long window into `content`
/// scrolled `offset` along: where the thumb starts along the track, and how long it is.
fn thumb(track: f32, view: f32, content: f32, offset: f32) -> (f32, f32) {
    if content <= view || track <= 0. {
        return (0., track.max(0.));
    }
    let len = (track * view / content).clamp(MIN_THUMB.min(track), track);
    let at = (track - len) * (offset / (content - view)).clamp(0., 1.);
    (at, len)
}

/// The offset that puts a thumb held `grab` pixels from its start under the pointer, `pointer`
/// pixels along the track.
fn offset_for(track: f32, view: f32, content: f32, pointer: f32, grab: f32) -> f32 {
    let (_, len) = thumb(track, view, content, 0.);
    let room = track - len;
    if room <= 0. || content <= view {
        return 0.;
    }
    ((pointer - grab) / room).clamp(0., 1.) * (content - view)
}

/// A wheel turn's pixels, sideways and down (gpui's signs: positive moves the content right
/// and down, so it scrolls back).
fn wheel_pixels(event: &ScrollEvent) -> (f32, f32) {
    match event.delta {
        ScrollDelta::Pixels(p) => (p.x.as_f32(), p.y.as_f32()),
        ScrollDelta::Lines(l) => (l.x * LINE * theme::scale(), l.y * LINE * theme::scale()),
    }
}

impl CodeBlocks {
    /// At the start of each frame: a block that was not drawn last frame left the screen, so it
    /// forgets being shown whole and how it was laid out.
    pub fn advance(&mut self) {
        let drawn = std::mem::take(&mut *self.drawn.borrow_mut());
        self.expanded.retain(|key| drawn.contains(key));
        self.laid.borrow_mut().retain(|key, _| drawn.contains(key));
        self.geometry
            .borrow_mut()
            .retain(|key, _| drawn.contains(key));
    }

    /// A chat scrolled: a turn of the wheel going on over it passes blocks by.
    pub fn chat_scrolled(&mut self) {
        self.chat_scrolled = Some(Instant::now());
    }

    /// Where a block was laid out, for tests.
    #[cfg(test)]
    pub fn viewport_of(&self, message: Id, index: usize) -> Option<Bounds<Pixels>> {
        self.laid
            .borrow()
            .get(&(message, index))
            .map(|l| l.viewport)
    }

    /// A scrollbar's track: where it starts in the window and how long it is, the visible
    /// length and the content's length along it.
    fn track(&self, key: CodeKey, axis: Axis) -> Option<(f32, f32, f32, f32)> {
        let viewport = self.laid.borrow().get(&key)?.viewport;
        let g = *self.geometry.borrow().get(&key)?;
        let scale = theme::scale();
        Some(match axis {
            Axis::Vertical => (
                viewport.top().as_f32(),
                g.view.height - if g.wide { PAD * scale } else { 0. },
                g.view.height,
                g.content.height,
            ),
            Axis::Horizontal => (
                viewport.left().as_f32(),
                g.view.width - if g.capped { BAR * scale } else { 0. },
                g.view.width,
                g.content.width,
            ),
        })
    }

    /// Scrolls a block to `offset` along `axis`, kept within its content.
    fn set(&mut self, key: CodeKey, axis: Axis, offset: f32) -> bool {
        let Some(g) = self.geometry.borrow().get(&key).copied() else {
            return false;
        };
        let at = self.offsets.entry(key).or_default();
        let old = *at;
        match axis {
            Axis::Horizontal => at.0 = offset.clamp(0., (g.content.width - g.view.width).max(0.)),
            Axis::Vertical => at.1 = offset.clamp(0., (g.content.height - g.view.height).max(0.)),
        }
        *at != old
    }

    fn offset(&self, key: CodeKey, axis: Axis) -> f32 {
        let at = self.offsets.get(&key).copied().unwrap_or_default();
        match axis {
            Axis::Horizontal => at.0,
            Axis::Vertical => at.1,
        }
    }

    /// The offset a thumb dragged or a track clicked at `at` (in the window) asks for.
    fn offset_at(&self, press: Press, at: Point<Pixels>) -> Option<f32> {
        let (start, track, view, content) = self.track(press.key, press.axis)?;
        let along = match press.axis {
            Axis::Vertical => at.y.as_f32(),
            Axis::Horizontal => at.x.as_f32(),
        } - start;
        let grab = match press.grab {
            Some(grab) => grab,
            None => thumb(track, view, content, 0.).1 / 2.,
        };
        Some(offset_for(track, view, content, along, grab))
    }

    /// A wheel event over a block. Whether the block took it (the chat then doesn't get it).
    fn wheel(&mut self, key: CodeKey, event: &ScrollEvent) -> (bool, bool) {
        let Some(g) = self.geometry.borrow().get(&key).copied() else {
            return (false, false);
        };
        let (dx, dy) = wheel_pixels(event);
        let m = event.modifiers;
        // Sideways only on purpose: Shift, which Windows turns sideways itself.
        if m.shift {
            let delta = if dx != 0. { dx } else { dy };
            if !g.wide || delta == 0. {
                return (false, false);
            }
            let offset = self.offset(key, Axis::Horizontal) - delta;
            return (true, self.set(key, Axis::Horizontal, offset));
        }
        if !g.capped || dy == 0. {
            return (false, false);
        }
        let now = Instant::now();
        let at = self.offset(key, Axis::Vertical);
        let can_scroll = if dy < 0. {
            at < g.content.height - g.view.height - 0.5
        } else {
            at > 0.5
        };
        let taker = wheel_taker(self.wheel, self.chat_scrolled, now, key, can_scroll);
        self.wheel = Some((now, taker));
        if taker == Taker::Chat {
            return (false, false);
        }
        (true, self.set(key, Axis::Vertical, at - dy))
    }
}

/// The corner buttons, placed while the frame is laid out: at the block's top right, or lower
/// while the block's top is scrolled out of the chat, so they stay in sight. Placed from this
/// frame's positions, they don't trail behind a scroll.
struct Corner {
    child: AnyElement,
    key: CodeKey,
    laid: Rc<RefCell<HashMap<CodeKey, Laid>>>,
    /// Where the chat's message list is this frame.
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// How far down the list the notices over it reach.
    below_notices: f32,
    /// The space kept on the right (the vertical scrollbar's).
    right: f32,
}

impl IntoElement for Corner {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Corner {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui_kit::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        // Covers the block; the buttons are placed in it.
        let zero = || gpui_kit::px(0.).into();
        let style = Style {
            position: Position::Absolute,
            inset: gpui_kit::Edges {
                top: zero(),
                right: zero(),
                bottom: zero(),
                left: zero(),
            },
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let size = self.child.layout_as_root(
            Size {
                width: AvailableSpace::MinContent,
                height: AvailableSpace::MinContent,
            },
            window,
            cx,
        );
        let inset = INSET * theme::scale();
        // Only the chat's own list keeps them in sight (not a block in search results).
        let middle = bounds.center().x;
        let area_top = self
            .area
            .get()
            .filter(|a| a.left() <= middle && middle <= a.right())
            .map(|a| a.top().as_f32() + self.below_notices);
        let top = corner_top(
            bounds.top().as_f32(),
            bounds.bottom().as_f32(),
            area_top,
            size.height.as_f32(),
            inset,
        );
        let left = bounds.right().as_f32() - self.right - inset - size.width.as_f32();
        self.child.prepaint_at(
            gpui_kit::point(gpui_kit::px(left), gpui_kit::px(top)),
            window,
            cx,
        );
        let mut laid = self.laid.borrow_mut();
        let entry = laid.entry(self.key).or_default();
        if entry.corner != size {
            entry.corner = size;
            window.request_animation_frame();
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

impl Shell {
    /// A fenced code block of a message: `text` is its selectable code, `record` what notes
    /// where that is drawn.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_code_block(
        &self,
        code: &str,
        language: Option<String>,
        text: StyledText,
        record: AnyElement,
        message: Id,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key: CodeKey = (message, index);
        let blocks = &self.code_blocks;
        blocks.drawn.borrow_mut().insert(key);
        let laid = blocks.laid.borrow().get(&key).copied();
        let scale = theme::scale();
        let pad = PAD * scale;
        let bar = BAR * scale;
        let inset = INSET * scale;
        let lines = code.split('\n').count().max(1);
        let single = lines == 1;
        let lines = lines as f32;
        // Until the block has been painted once, the line height of the last block painted, or
        // gpui's usual one.
        let line_height = laid
            .map(|l| l.line_height)
            .filter(|h| *h > 0.)
            .or_else(|| Some(blocks.line_height.get()).filter(|h| *h > 0.))
            .unwrap_or(theme::secondary_size().as_f32() * 1.618);
        let text_size = laid.map(|l| l.text).filter(|s| s.height.as_f32() > 0.);
        let text_height = text_size.map_or(lines * line_height, |s| s.height.as_f32());
        // A single line stays level with the text beside the block; it ends before the
        // buttons instead.
        let header_row = !single && laid.is_some_and(|l| l.header_row);
        let top = if header_row { HEADER * scale } else { pad };
        let content = Size {
            width: text_size.map_or(0., |s| s.width.as_f32()) + 2. * pad,
            height: top + text_height + pad,
        };
        let mut cap = MAX_LINES * line_height;
        if let Some(list) = self.selection.list.get() {
            cap = cap.min(list.size.height.as_f32() * MAX_SHARE);
        }
        let cap = top + cap.max(MIN_LINES * line_height) + pad;
        let long = content.height > cap + 0.5;
        let expanded = blocks.expanded.contains(&key);
        let capped = long && !expanded;
        // The buttons sit left of the vertical scrollbar, never on it.
        let right = if capped { bar } else { 0. };
        let caption = language.filter(|l| !l.is_empty());
        // Until they are laid out once, a guess at how wide the buttons are.
        let corner_width = laid
            .map(|l| l.corner.width.as_f32())
            .filter(|w| *w > 0.)
            .unwrap_or(
                (28. + if long { 30. } else { 0. }
                    + caption
                        .as_ref()
                        .map_or(0., |c| c.chars().count() as f32 * 7. + 8.))
                    * scale,
            );
        // What a single line keeps free on its right for the buttons.
        let reserve = if single {
            corner_width + 2. * inset
        } else {
            0.
        };
        let view_width = laid.map_or(0., |l| l.viewport.size.width.as_f32());
        let view = Size {
            width: view_width,
            height: if capped { cap } else { content.height },
        };
        let wide = view_width > 0. && content.width > view_width + 0.5;
        blocks.geometry.borrow_mut().insert(
            key,
            Geometry {
                view,
                content,
                capped,
                wide,
            },
        );
        let max_x = if wide { content.width - view.width } else { 0. };
        let max_y = if capped {
            content.height - view.height
        } else {
            0.
        };
        let x = blocks.offset(key, Axis::Horizontal).clamp(0., max_x);
        let y = blocks.offset(key, Axis::Vertical).clamp(0., max_y);

        let id = format!("code-{message}-{index}");
        let hover = SharedString::from(format!("{id}-hover"));
        let copy_id = SharedString::from(format!("{id}-copy"));
        let expand_id = SharedString::from(format!("{id}-expand"));
        let button_hover =
            |id: &SharedString| format!("{:?}-hover", gpui_kit::ElementId::from(id.clone()));
        let copied = self.copied.as_deref() == Some(copy_id.as_ref());
        let shown = self.is_hovered(&hover)
            || self.is_hovered(&button_hover(&copy_id))
            || self.is_hovered(&button_hover(&expand_id))
            || copied
            || blocks.press.is_some_and(|p| p.key == key);

        // The corner: the language, "Show all" for a long block, and the copy button. The
        // buttons take clicks but let the wheel through to what is under them.
        let copy_text = code.to_owned();
        let copy_button = copy_id.to_string();
        let buttons = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .with_spring(
                SharedString::from(format!("{id}-corner")),
                gpui_kit::SpringAnimation::new(theme::paced(crate::hover::HOVER_SPRING))
                    .to(if shown { 1. } else { FAINT }),
                |d, t| d.opacity(t.clamp(0., 1.)),
            )
            .children(caption.map(|language| {
                div()
                    .px(px(4.))
                    .font_family(theme::font())
                    .text_size(theme::caption_size())
                    .text_color(theme::text_tertiary())
                    .child(language)
            }))
            .when(long, |d| {
                d.child(
                    ui::icon_button_with(
                        self,
                        expand_id.clone(),
                        {
                            let turn = SharedString::from(format!("{expand_id}-turn"));
                            move |color| {
                                // Turns over on a spring both ways, like the other chevrons.
                                icon(assets::CHEVRON_DOWN, 18., color)
                                    .with_spring(
                                        turn.clone(),
                                        gpui_kit::SpringAnimation::new(theme::paced(
                                            crate::theme::SPRING_SOFT,
                                        ))
                                        .to(expanded),
                                        |i, phase| {
                                            i.with_transformation(gpui_kit::Transformation::rotate(
                                                gpui_kit::radians(std::f32::consts::PI * phase.0),
                                            ))
                                        },
                                    )
                                    .into_any_element()
                            }
                        },
                        cx,
                    )
                    .block_mouse_except_scroll()
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(if expanded {
                            "Show less"
                        } else {
                            "Show all"
                        })
                        .build(window, cx)
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let blocks = &mut this.code_blocks;
                        if !blocks.expanded.remove(&key) {
                            blocks.expanded.insert(key);
                        }
                        cx.notify();
                    })),
                )
            })
            .child(
                ui::tip_button(
                    self,
                    copy_id.clone(),
                    if copied { assets::CHECK } else { assets::COPY },
                    if copied { "Copied" } else { "Copy" },
                    cx,
                )
                .block_mouse_except_scroll()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.copy_quietly(copy_button.clone(), copy_text.clone(), cx);
                })),
            );
        let corner = Corner {
            child: buttons.into_any_element(),
            key,
            laid: blocks.laid.clone(),
            area: self.selection.list.clone(),
            below_notices: self.notices_bottom() * scale,
            right,
        };

        // Paints note the block's size, and ask for one more frame when it changed, so the cap
        // and the scrollbars follow at once.
        let laid_view = blocks.laid.clone();
        let viewport_recorder = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let mut laid = laid_view.borrow_mut();
                let entry = laid.entry(key).or_default();
                let changed = entry.viewport.size != bounds.size;
                entry.viewport = bounds;
                if changed {
                    window.request_animation_frame();
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let layout = text.layout().clone();
        let laid_text = blocks.laid.clone();
        let last_line_height = blocks.line_height.clone();
        let text_recorder = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                // Every line on one row: the widest line's width, a line height per line. (The
                // text's own box may be narrower than its lines.)
                let lines = layout.line_layouts();
                let first = lines
                    .first()
                    .map_or(0., |l| l.unwrapped_layout.width.as_f32());
                let widest = lines
                    .iter()
                    .map(|l| l.unwrapped_layout.width)
                    .max()
                    .unwrap_or_default();
                let height = layout.line_height().as_f32();
                let size = Size {
                    width: widest,
                    height: gpui_kit::px(height * lines.len().max(1) as f32),
                };
                let mut laid = laid_text.borrow_mut();
                let entry = laid.entry(key).or_default();
                let room = entry.viewport.size.width.as_f32() - right - 2. * inset;
                let row = first + 2. * pad + entry.corner.width.as_f32() > room;
                last_line_height.set(height);
                let changed =
                    entry.text != size || entry.line_height != height || entry.header_row != row;
                entry.text = size;
                entry.line_height = height;
                entry.header_row = row;
                if changed {
                    window.request_animation_frame();
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let viewport = div()
            .relative()
            .min_w_0()
            .overflow_hidden()
            .h(gpui_kit::px(view.height))
            // A single line ends before the buttons, so none of it shows under them.
            .mr(gpui_kit::px(reserve))
            .child(viewport_recorder)
            .child(
                // Out of the flow, so its unwrapped lines never widen the chat: the block's
                // height is worked out from its lines instead.
                div()
                    .absolute()
                    .top(gpui_kit::px(-y))
                    .left(gpui_kit::px(-x))
                    .pt(gpui_kit::px(top))
                    .pb(gpui_kit::px(pad))
                    .px(gpui_kit::px(pad))
                    .whitespace_nowrap()
                    .child(div().relative().child(text).child(text_recorder)),
            )
            .child(record);

        let thumb_color = theme::alpha(theme::text_tertiary(), if shown { 0.9 } else { 0.5 });
        let scrollbar = |axis: Axis| {
            let (track, view_len, content_len, offset) = match axis {
                Axis::Vertical => (
                    view.height - if wide { pad } else { 0. },
                    view.height,
                    content.height,
                    y,
                ),
                Axis::Horizontal => (
                    view.width - if capped { bar } else { 0. },
                    view.width,
                    content.width,
                    x,
                ),
            };
            let (at, len) = thumb(track, view_len, content_len, offset);
            let thumb_el = div()
                .absolute()
                .rounded_full()
                .bg(thumb_color)
                .map(|d| match axis {
                    Axis::Vertical => d
                        .top(gpui_kit::px(at))
                        .h(gpui_kit::px(len))
                        .right(px((BAR - THUMB) / 2.))
                        .w(px(THUMB)),
                    Axis::Horizontal => d
                        .left(gpui_kit::px(at))
                        .w(gpui_kit::px(len))
                        .bottom(px((PAD - THUMB) / 2.))
                        .h(px(THUMB)),
                });
            let name = match axis {
                Axis::Vertical => "v",
                Axis::Horizontal => "h",
            };
            div()
                .id(SharedString::from(format!("{id}-{name}bar")))
                .absolute()
                .map(|d| match axis {
                    Axis::Vertical => d.top_0().right_0().w(px(BAR)).h(gpui_kit::px(track)),
                    // In the bottom padding, so it doesn't make the block taller.
                    Axis::Horizontal => d.bottom_0().left_0().h(px(PAD)).w(gpui_kit::px(track)),
                })
                // Takes presses, but the wheel goes on to the block (and maybe the chat).
                .block_mouse_except_scroll()
                .cursor_default()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let blocks = &mut this.code_blocks;
                        let Some((start, track, view_len, content_len)) = blocks.track(key, axis)
                        else {
                            return;
                        };
                        let along = match axis {
                            Axis::Vertical => event.position.y.as_f32(),
                            Axis::Horizontal => event.position.x.as_f32(),
                        } - start;
                        let offset = blocks.offset(key, axis);
                        let (at, len) = thumb(track, view_len, content_len, offset);
                        let on_thumb = (at..=at + len).contains(&along);
                        blocks.press = Some(Press {
                            key,
                            axis,
                            grab: on_thumb.then_some(along - at),
                        });
                        cx.notify();
                    }),
                )
                .child(thumb_el)
        };

        let block = div()
            .id(SharedString::from(id.clone()))
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .rounded(theme::radius_small())
            .bg(theme::code_background())
            .border_1()
            .border_color(theme::border())
            .font_family(theme::mono_font())
            .text_size(theme::secondary_size())
            .on_hover(self.track_hover(hover, cx))
            .when(capped || wide, |d| {
                d.on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                    let (took, moved) = this.code_blocks.wheel(key, event);
                    if took {
                        cx.stop_propagation();
                    }
                    if moved {
                        cx.notify();
                    }
                }))
            })
            .child(viewport)
            .when(capped && y < max_y - 0.5, |d| {
                let background = theme::code_background();
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(FADE))
                        .bg(gpui_kit::linear_gradient(
                            180.,
                            gpui_kit::linear_color_stop(theme::alpha(background, 0.), 0.),
                            gpui_kit::linear_color_stop(background, 1.),
                        )),
                )
            })
            .when(capped, |d| d.child(scrollbar(Axis::Vertical)))
            .when(wide, |d| d.child(scrollbar(Axis::Horizontal)))
            .child(corner);
        block.into_any_element()
    }

    /// While a code block's scrollbar is held: follows the mouse in the whole window. It goes
    /// in the root.
    pub fn code_scroll_catcher(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.code_blocks.press?;
        let this = cx.entity().downgrade();
        Some(
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let moved = this.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let _ = moved.update(cx, |this, cx| {
                            let blocks = &mut this.code_blocks;
                            let Some(press) = blocks.press else { return };
                            if press.grab.is_none() {
                                return;
                            }
                            if event.pressed_button != Some(MouseButton::Left) {
                                blocks.press = None;
                                cx.notify();
                                return;
                            }
                            if let Some(offset) = blocks.offset_at(press, event.position)
                                && blocks.set(press.key, press.axis, offset)
                            {
                                cx.notify();
                            }
                        });
                    });
                    let released = this.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                            return;
                        }
                        cx.stop_propagation();
                        let _ = released.update(cx, |this, cx| {
                            let blocks = &mut this.code_blocks;
                            let Some(press) = blocks.press.take() else {
                                return;
                            };
                            // A click on the track brings the thumb there, when it is let go.
                            if press.grab.is_none()
                                && let Some(offset) = blocks.offset_at(press, event.position)
                            {
                                blocks.set(press.key, press.axis, offset);
                            }
                            cx.notify();
                        });
                    });
                },
            )
            .absolute()
            .size_0()
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u64) -> CodeKey {
        (Id(n), 0)
    }

    #[test]
    fn a_turn_of_the_wheel_over_the_chat_passes_blocks_by() {
        let now = Instant::now();
        let ms = |n| Duration::from_millis(n);
        // The chat scrolled a moment ago: the wheel goes on scrolling it.
        let chat = Some(now - ms(100));
        assert_eq!(wheel_taker(None, chat, now, key(1), true), Taker::Chat);
        // The chat has been still for a while: a new turn scrolls the block.
        let still = Some(now - ms(2000));
        assert_eq!(
            wheel_taker(None, still, now, key(1), true),
            Taker::Block(key(1))
        );
        // ...unless the block is at its end that way.
        assert_eq!(wheel_taker(None, still, now, key(1), false), Taker::Chat);
    }

    #[test]
    fn a_turn_of_the_wheel_keeps_scrolling_what_it_started_on() {
        let now = Instant::now();
        let ms = |n| Duration::from_millis(n);
        let still = Some(now - ms(2000));
        let on_block = Some((now - ms(50), Taker::Block(key(1))));
        // At the block's end, the rest of the turn doesn't spill into the chat.
        assert_eq!(
            wheel_taker(on_block, still, now, key(1), false),
            Taker::Block(key(1))
        );
        // Over another block, the chat's turn goes on.
        assert_eq!(wheel_taker(on_block, still, now, key(2), true), Taker::Chat);
        let on_chat = Some((now - ms(50), Taker::Chat));
        assert_eq!(wheel_taker(on_chat, still, now, key(1), true), Taker::Chat);
        // A pause ends the turn.
        let paused = Some((now - ms(1000), Taker::Chat));
        assert_eq!(
            wheel_taker(paused, still, now, key(1), true),
            Taker::Block(key(1))
        );
    }

    #[test]
    fn the_buttons_stay_in_sight_within_their_block() {
        // The whole block shows: its top corner.
        assert_eq!(corner_top(100., 500., Some(50.), 28., 2.), 102.);
        assert_eq!(corner_top(100., 500., None, 28., 2.), 102.);
        // Its top is scrolled out of sight: just under the chat's top.
        assert_eq!(corner_top(100., 500., Some(300.), 28., 2.), 302.);
        // Never past its bottom.
        assert_eq!(corner_top(100., 500., Some(490.), 28., 2.), 470.);
        // A block lower than the buttons keeps them at its top.
        assert_eq!(corner_top(100., 120., Some(300.), 28., 2.), 102.);
    }

    #[test]
    fn a_thumb_shows_how_much_is_visible_and_where() {
        // A quarter visible: a quarter of the track.
        assert_eq!(thumb(200., 100., 400., 0.), (0., 50.));
        // Scrolled all the way: at the end of the track.
        assert_eq!(thumb(200., 100., 400., 300.), (150., 50.));
        // Halfway.
        assert_eq!(thumb(200., 100., 400., 150.), (75., 50.));
        // Past the ends, it stays on the track.
        assert_eq!(thumb(200., 100., 400., 900.), (150., 50.));
        assert_eq!(thumb(200., 100., 400., -5.), (0., 50.));
        // Everything visible: the whole track.
        assert_eq!(thumb(200., 100., 80., 0.), (0., 200.));
    }

    #[test]
    fn a_thumb_never_gets_too_short_to_grab() {
        let (_, len) = thumb(200., 100., 100_000., 0.);
        assert_eq!(len, MIN_THUMB);
        let (at, _) = thumb(200., 100., 100_000., 99_900.);
        assert_eq!(at, 200. - MIN_THUMB);
    }

    #[test]
    fn dragging_a_thumb_scrolls_in_step_with_it() {
        // Held 10 px into the thumb: the thumb's start follows the pointer.
        assert_eq!(offset_for(200., 100., 400., 10., 10.), 0.);
        assert_eq!(offset_for(200., 100., 400., 85., 10.), 150.);
        assert_eq!(offset_for(200., 100., 400., 160., 10.), 300.);
        // Past the ends it stops there.
        assert_eq!(offset_for(200., 100., 400., 500., 10.), 300.);
        assert_eq!(offset_for(200., 100., 400., -50., 10.), 0.);
        // Nothing to scroll.
        assert_eq!(offset_for(200., 100., 80., 50., 10.), 0.);
    }

    #[test]
    fn the_thumb_lands_where_the_offset_puts_it() {
        for offset in [0., 37., 150., 300.] {
            let (at, _) = thumb(200., 100., 400., offset);
            let back = offset_for(200., 100., 400., at + 5., 5.);
            assert!((back - offset).abs() < 0.01, "{offset} -> {back}");
        }
    }
}
