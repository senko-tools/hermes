//! Several windows can draw the shell: the main one, and (#105) the call window and popped-out
//! chats. One of them at a time owns what opens over a window: menus, dialogs, popups, the
//! picture viewer and text selection. It is the window last pressed or typed in
//! (`Shell::surface`); a press in another window closes what was open and makes that one the
//! owner. Only the owner draws those layers, and what they measure while painting (where popup
//! triggers, bordered bars and selectable text are) is kept per window, so a press is matched
//! against its own window's places.

use std::collections::{HashMap, HashSet};

use gpui_kit::{
    AnyElement, Context, Div, InteractiveElement as _, ParentElement as _, Styled as _, Window,
};
use gpui_kit::{SharedString, WindowId};

use super::Shell;

/// Whether a window of the shell other than the main one is open.
#[derive(Default)]
pub enum ExtraWindow {
    #[default]
    Closed,
    /// Opens once the shell's update is over (Windows draws a window while opening it, and its
    /// drawing reads the shell).
    Opening,
    Open(gpui_kit::AnyWindowHandle),
}

impl ExtraWindow {
    pub fn handle(&self) -> Option<gpui_kit::AnyWindowHandle> {
        match self {
            ExtraWindow::Open(handle) => Some(*handle),
            _ => None,
        }
    }

    pub fn is_closed(&self) -> bool {
        matches!(self, ExtraWindow::Closed)
    }
}

/// Something kept per window: what that window measured or noted while it was drawn last.
pub type PerWindow<T> = std::rc::Rc<std::cell::RefCell<HashMap<WindowId, T>>>;

/// The id of `window`.
pub fn window_id(window: &Window) -> WindowId {
    window.window_handle().window_id()
}

impl Shell {
    /// Whether `window` owns menus, dialogs and the selection now.
    pub fn is_surface(&self, window: &Window) -> bool {
        self.surface.get() == window_id(window)
    }

    /// A press or key in `window`: it owns what opens over windows from now on. What was open in
    /// another one closes.
    pub fn enter_surface(&mut self, window: &Window, cx: &mut Context<Self>) {
        let id = window_id(window);
        if self.surface.get() == id {
            return;
        }
        for overlay in crate::overlay::Overlay::ESCAPE_ORDER {
            if self.overlay_open(overlay) {
                self.close_overlay(overlay, cx);
            }
        }
        self.surface.set(id);
        self.viewport = window.viewport_size();
        self.selection.enter_window(id);
        cx.notify();
    }

    /// At the start of each window's frame: what it measured in its last frame is cleared before
    /// it paints again, hovers it no longer draws end, and its selection follows the pointer.
    pub fn begin_window_frame(&mut self, window: &mut Window) {
        let id = window_id(window);
        self.rendering.set(Some(id));
        self.reader_on.set(window.is_a11y_active());
        let before_menu = self.before_menu.as_ref().map(|(before, _)| before);
        self.walking = (self.chats.iter())
            .find(|(_, view)| view.walk.is_focused(window) || Some(&view.walk) == before_menu)
            .map(|(key, _)| key.clone());
        // What draws now measures itself against this window; menus and popups against the
        // window they open in.
        self.scale = window.scale_factor();
        if self.surface.get() == id {
            self.viewport = window.viewport_size();
        }
        self.popup_triggers
            .borrow_mut()
            .entry(id)
            .or_default()
            .clear();
        self.popup_bars.borrow_mut().entry(id).or_default().clear();
        // Hovers this window drew last time, or another window still draws, stay. One that went
        // away under the pointer (a Leave button that hid itself) never heard the pointer leave,
        // and would show its hover when it comes back.
        let drawn = {
            let mut tracked = self.hover_tracked.borrow_mut();
            let mine = tracked.insert(id, HashSet::new()).unwrap_or_default();
            let mut drawn: HashSet<SharedString> = mine;
            for (other, keys) in tracked.iter() {
                if *other != id {
                    drawn.extend(keys.iter().cloned());
                }
            }
            drawn
        };
        self.hovered.retain(|key| drawn.contains(key));
        if self.surface.get() == id {
            self.advance_selection(window);
        }
        self.selection.begin_window_frame(id);
    }

    /// A window other than the main one closed: what it noted goes, and the main window owns
    /// menus and dialogs again.
    pub fn end_window(&mut self, id: WindowId, cx: &mut Context<Self>) {
        self.popup_triggers.borrow_mut().remove(&id);
        self.popup_bars.borrow_mut().remove(&id);
        self.hover_tracked.borrow_mut().remove(&id);
        self.selection.end_window(id);
        if self.surface.get() == id {
            self.surface.set(self.window.window_id());
            self.selection.enter_window(self.window.window_id());
        }
        cx.notify();
    }

    /// The listeners every window's root has: a press or key there makes it the owner, and each
    /// press starts with nothing closed by it.
    pub fn surface_root(&self, root: Div, cx: &mut Context<Self>) -> Div {
        // Every press in the window, also on what blocks the pointer from what lies under it
        // (a root's own press listener hears only presses nothing above it took).
        let shell = cx.entity().downgrade();
        let presses = gpui_kit::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let shell = shell.clone();
                window.on_mouse_event(move |_: &gpui_kit::MouseDownEvent, phase, window, cx| {
                    if phase != gpui_kit::DispatchPhase::Capture {
                        return;
                    }
                    let _ = shell.update(cx, |this, cx| {
                        this.enter_surface(window, cx);
                        // Each press starts with nothing closed by it. Captured here, before the
                        // popups' own "pressed outside" listeners and before any element could
                        // stop it. A popup closed some other way (Escape, an entry chosen) is
                        // forgotten at the next press too.
                        this.dismissed_by_press = None;
                        // Any press lets go of the video Space plays and pauses; a press on a
                        // video takes it again when it is let go (its click).
                        this.media.focused = None;
                    });
                });
            },
        )
        .absolute()
        .size_0();
        root.child(presses)
            .capture_key_down(cx.listener(|this, _, window, cx| this.enter_surface(window, cx)))
            // After any element has seen the release: it bubbles from them up to here.
            .on_mouse_up(
                gpui_kit::MouseButton::Right,
                cx.listener(|this, _, _, _| this.right_pressed = None),
            )
            .on_mouse_up_out(
                gpui_kit::MouseButton::Right,
                cx.listener(|this, _, _, _| this.right_pressed = None),
            )
    }

    /// What only the owner window draws over its content: the catchers of drags and scrolls,
    /// dialogs, popups and the menu.
    pub fn surface_layers(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if !self.is_surface(window) {
            return Vec::new();
        }
        let mut layers: Vec<AnyElement> = Vec::new();
        layers.extend(self.media_scrub_catcher(cx));
        layers.extend(self.selection_catcher(cx));
        layers.extend(self.code_scroll_catcher(cx));
        crate::modal::begin_layers(cx);
        layers.extend(self.render_modals(cx));
        // A menu has the keyboard while it is open.
        if self.menu.is_none() {
            // The menu that closed gives it back, unless what it did took it.
            if let Some((before, own)) = self.before_menu.take()
                && window
                    .focused(cx)
                    .is_none_or(|now| now == self.root_focus || own.contains(&now, window))
            {
                before.focus(window, cx);
            }
            crate::modal::end_layers(&self.root_focus, window, cx);
        } else if self.reader_on.get() {
            self.read_menu(window, cx);
        }
        layers.extend(self.render_menu());
        layers
    }
}
