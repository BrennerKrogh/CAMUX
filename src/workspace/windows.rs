//! More windows: an item dragged out of camux opens in a window of its own,
//! for another monitor. Every window shows the same workspace, in the same
//! theme; each has its own layout of terminals and menus. Items move between
//! windows by dragging, and closing a window brings its terminals back to
//! the main one. The browser stays in the main window.

use eframe::egui::{
    self, Align2, FontId, Id, LayerId, Order, Pos2, Rect, Response, Stroke, StrokeKind, Ui,
    ViewportBuilder, ViewportId, pos2, vec2,
};

use super::Workspace;
use super::layout::{Node, PaneId};
use super::tiles::{self, Drop};
use crate::app::Menu;
use crate::theme::Palette;

/// The main window, the one with the toolbar.
pub const MAIN: u32 = 0;
/// Smallest size a window opened by dragging an item out gets.
const NEW_WINDOW_MIN: egui::Vec2 = egui::vec2(360.0, 240.0);

/// A window other than the main one.
pub(super) struct Window {
    /// Stays with the window for good; one of the workspace's ids.
    pub key: u32,
    /// `None` once everything has left it; it is then dropped.
    pub layout: Option<Node>,
    /// Where it was last seen on screen, in points: the outer position and
    /// the inner size.
    pub frame: Option<Rect>,
    /// Where it was put when it last appeared. Given to the window every
    /// frame unchanged, so that moving the window by hand is not undone.
    pub opened: Option<Rect>,
}

/// What a window held when it was last drawn, in its own coordinates.
pub(super) struct Frame {
    /// The window's content on screen, in points.
    pub screen: Option<Rect>,
    /// Where the terminals and menus go.
    pub area: Rect,
    pub items: Vec<(PaneId, Rect)>,
    pub terminals: Vec<(PaneId, Rect)>,
    pub menus: Vec<(Menu, Rect)>,
    /// The pointer, as this window saw it.
    pub pointer: Option<Pos2>,
    pub button_down: bool,
}

/// An item being dragged to a new place, possibly in another window.
pub(super) struct Drag {
    pub item: PaneId,
    /// The window it is being dragged from.
    pub from: u32,
    pub from_rect: Rect,
    /// The window under the pointer and the pointer there.
    pub over: Option<(u32, Pos2)>,
    /// Where it would land.
    pub drop: Option<(u32, Drop)>,
    /// The pointer is outside every camux window.
    pub outside: bool,
}

/// The native window of `window`.
pub fn viewport_id(window: u32) -> ViewportId {
    if window == MAIN {
        ViewportId::ROOT
    } else {
        ViewportId::from_hash_of(("camux-window", window))
    }
}

impl Workspace {
    /// Every layout: the main window's, then each other window's.
    pub(super) fn all_layouts(&self) -> impl Iterator<Item = &Node> {
        self.layout
            .iter()
            .chain(self.windows.iter().filter_map(|window| window.layout.as_ref()))
    }

    pub(super) fn all_layouts_mut(&mut self) -> impl Iterator<Item = &mut Node> {
        self.layout.iter_mut().chain(
            self.windows
                .iter_mut()
                .filter_map(|window| window.layout.as_mut()),
        )
    }

    pub(super) fn layout_of(&self, window: u32) -> Option<&Node> {
        if window == MAIN {
            self.layout.as_ref()
        } else {
            self.windows
                .iter()
                .find(|shown| shown.key == window)?
                .layout
                .as_ref()
        }
    }

    pub(super) fn layout_of_mut(&mut self, window: u32) -> Option<&mut Node> {
        if window == MAIN {
            self.layout.as_mut()
        } else {
            self.windows
                .iter_mut()
                .find(|shown| shown.key == window)?
                .layout
                .as_mut()
        }
    }

    /// Replaces a window's layout. The main window is never left with
    /// nothing: an empty place takes over, where a session can be started.
    pub(super) fn set_layout(&mut self, window: u32, layout: Option<Node>) {
        if window == MAIN {
            self.layout = Some(layout.unwrap_or_else(|| Node::Pane(self.take_id())));
        } else if let Some(shown) = self.windows.iter_mut().find(|shown| shown.key == window) {
            shown.layout = layout;
        }
    }

    /// The window holding item `id`.
    pub(super) fn window_of(&self, id: PaneId) -> Option<u32> {
        if self.layout.as_ref().is_some_and(|layout| layout.panes().contains(&id)) {
            return Some(MAIN);
        }
        self.windows
            .iter()
            .find(|window| {
                window
                    .layout
                    .as_ref()
                    .is_some_and(|layout| layout.panes().contains(&id))
            })
            .map(|window| window.key)
    }

    /// Takes item `id` out of whichever window holds it.
    pub(super) fn remove_item(&mut self, id: PaneId) {
        if let Some(window) = self.window_of(id) {
            let rest = self.layout_of(window).cloned().and_then(|layout| layout.without(id));
            self.set_layout(window, rest);
            self.tidy_windows();
        }
    }

    /// Drops windows that hold nothing, and the main window's empty place
    /// once a terminal is back in it.
    pub(super) fn tidy_windows(&mut self) {
        self.windows.retain(|window| window.layout.is_some());
        if self.panes.is_empty() {
            return;
        }
        while let Some(layout) = &self.layout
            && let Some(vacant) = self.vacant_in(layout)
            && layout.panes().len() > 1
        {
            self.layout = self.layout.take().and_then(|layout| layout.without(vacant));
        }
    }

    /// Whether `window` has anything to show.
    fn has_visible_items(&self, window: &Window) -> bool {
        window.layout.as_ref().is_some_and(|layout| {
            layout.panes().into_iter().any(|id| {
                !self
                    .tiles
                    .iter()
                    .any(|tile| tile.id == id && tile.hidden)
            })
        })
    }

    /// Terminals and menus showing, in every window.
    pub(super) fn visible_item_count(&self) -> usize {
        self.all_layouts()
            .flat_map(Node::panes)
            .filter(|id| {
                self.is_terminal(*id)
                    || self.tiles.iter().any(|tile| tile.id == *id && !tile.hidden)
            })
            .count()
    }

    /// The windows other than the main one that have something to show,
    /// with how each is to be opened.
    pub fn shown_windows(&mut self) -> Vec<(u32, ViewportBuilder)> {
        let showing: Vec<bool> = self
            .windows
            .iter()
            .map(|window| self.has_visible_items(window))
            .collect();
        let mut shown = Vec::new();
        for (window, showing) in self.windows.iter_mut().zip(showing) {
            if !showing {
                // Next time, it opens where it was last seen.
                window.opened = None;
                continue;
            }
            let rect = *window.opened.get_or_insert(
                window
                    .frame
                    .unwrap_or_else(|| Rect::from_min_size(pos2(120.0, 120.0), vec2(900.0, 600.0))),
            );
            let builder = ViewportBuilder::default()
                .with_title("camux")
                .with_position(rect.min)
                .with_inner_size(rect.size())
                .with_min_inner_size([240.0, 160.0]);
            shown.push((window.key, builder));
        }
        shown
    }

    /// Forgets where the windows were put, so they open where they were
    /// last seen the next time they show. For when the workspace leaves the
    /// screen, which closes its windows.
    pub(super) fn forget_opened_windows(&mut self) {
        for window in &mut self.windows {
            window.opened = None;
        }
    }

    /// The user closed `window`: its terminals go back to the main window
    /// and its menus close, keeping their place there for next time.
    pub fn close_window(&mut self, window: u32) {
        let Some(layout) = self.layout_of(window).cloned() else {
            return;
        };
        for id in layout.panes() {
            if self.is_terminal(id) {
                self.remove_item(id);
                self.place(id);
            } else if let Some(tile) = self.tiles.iter_mut().find(|tile| tile.id == id) {
                tile.hidden = true;
            }
        }
        self.tidy_windows();
        self.save_soon();
    }

    /// Opens item `id` in a new window at `position` on screen, `size` big.
    fn detach(&mut self, id: PaneId, position: Pos2, size: egui::Vec2) {
        self.remove_item(id);
        let key = self.take_id();
        let frame = Rect::from_min_size(position - vec2(40.0, 14.0), size.max(NEW_WINDOW_MIN));
        self.windows.push(Window {
            key,
            layout: Some(Node::Pane(id)),
            frame: Some(frame),
            opened: None,
        });
        if self.is_terminal(id) {
            self.focus(id);
        }
        self.save_soon();
    }

    /// Records what `window` showed this frame, and where it is on screen.
    pub(super) fn record_frame(&mut self, ui: &Ui, window: u32, frame: Frame) {
        if window != MAIN
            && let Some(shown) = self.windows.iter_mut().find(|shown| shown.key == window)
        {
            let (outer, inner) = ui.input(|input| {
                let viewport = input.viewport();
                (viewport.outer_rect, viewport.inner_rect)
            });
            if let (Some(outer), Some(inner)) = (outer, inner) {
                shown.frame = Some(Rect::from_min_size(outer.min, inner.size()));
            }
        }
        self.frames.insert(window, frame);
        self.drawn.insert(window);
    }

    /// The window that has the keyboard should be `window`: set when the
    /// keyboard moves to a pane there.
    pub fn take_raise(&mut self) -> Option<u32> {
        self.raise.take()
    }

    /// Starts a drag from one of `window`'s handles, and selects what is
    /// clicked.
    pub(super) fn note_handles(&mut self, window: u32, handles: &[(PaneId, Response)]) {
        for (id, handle) in handles {
            if handle.drag_started() {
                let from_rect = self
                    .frames
                    .get(&window)
                    .and_then(|frame| frame.items.iter().find(|(item, _)| item == id))
                    .map(|(_, rect)| *rect)
                    .unwrap_or(handle.rect);
                self.drag = Some(Drag {
                    item: *id,
                    from: window,
                    from_rect,
                    over: None,
                    drop: None,
                    outside: false,
                });
            }
            if handle.clicked() {
                self.focus(*id);
            }
        }
    }

    /// Marks, in `window`, the item being dragged and where it would land.
    pub(super) fn paint_drag(&self, ui: &Ui, window: u32) {
        let Some(drag) = &self.drag else {
            return;
        };
        let palette = Palette::for_ui(ui);
        // Above everything else egui draws.
        let painter = ui
            .ctx()
            .layer_painter(LayerId::new(Order::Foreground, Id::unique("camux-drag")));
        if drag.from == window {
            painter.rect_filled(drag.from_rect, 0, palette.plane.gamma_multiply(0.55));
            if drag.outside {
                let text = if self.is_browser(drag.item) {
                    "The browser stays in the main window"
                } else {
                    "Release to open in a new window"
                };
                painter.text(
                    drag.from_rect.center(),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(14.0),
                    palette.text,
                );
            }
        }
        if let Some((target, drop)) = &drag.drop
            && *target == window
        {
            painter.rect_filled(drop.preview, 4, palette.accent.gamma_multiply(0.25));
            painter.rect_stroke(
                drop.preview,
                4,
                Stroke::new(2.0, palette.accent),
                StrokeKind::Inside,
            );
        }
        if let Some((over, pointer)) = drag.over
            && over == window
        {
            let title = self.item_title(drag.item);
            let text = painter.layout_no_wrap(title, FontId::proportional(12.0), palette.text);
            let label = Rect::from_min_size(pointer + vec2(14.0, 16.0), text.size() + vec2(16.0, 8.0));
            painter.rect_filled(label, 4, palette.surface);
            painter.rect_stroke(label, 4, Stroke::new(1.0, palette.accent), StrokeKind::Inside);
            painter.galley(label.min + vec2(8.0, 4.0), text, palette.text);
        }
    }

    /// Call once per frame after every window is drawn. Follows a drag
    /// across windows and, on release, moves the item: beside another item,
    /// along a window's edge, or, outside every window, into a new one.
    pub fn end_frame(&mut self, ctx: &egui::Context) {
        let drawn = std::mem::take(&mut self.drawn);
        self.frames.retain(|window, _| drawn.contains(window));
        let Some(drag) = &self.drag else {
            return;
        };
        let Some(origin) = self.frames.get(&drag.from) else {
            self.drag = None;
            return;
        };
        let item = drag.item;
        let browser = self.is_browser(item);

        // Where the pointer is and whether the button is still down. The
        // system knows even outside camux's windows; a window only knows
        // while the pointer is over it.
        let global = origin.screen.and(pointer::global());
        let (over, outside, down, screen_pointer) = match global {
            Some((position, down)) => {
                let over = std::iter::once(MAIN)
                    .chain(self.windows.iter().map(|window| window.key))
                    .find_map(|window| {
                        let screen = self.frames.get(&window)?.screen?;
                        screen
                            .contains(position)
                            .then(|| (window, position - screen.min.to_vec2()))
                    });
                (over, over.is_none(), down, Some(position))
            }
            None => (
                origin.pointer.map(|pointer| (drag.from, pointer)),
                false,
                origin.button_down,
                None,
            ),
        };
        let drop = over.and_then(|(window, pointer)| {
            if browser && window != MAIN {
                return None;
            }
            let frame = self.frames.get(&window)?;
            if !frame.area.contains(pointer) {
                return None;
            }
            tiles::drop_at(pointer, frame.area, &frame.items, item).map(|drop| (window, drop))
        });

        if down {
            if let Some(drag) = &mut self.drag {
                drag.over = over;
                drag.drop = drop;
                drag.outside = outside;
            }
            // Every window draws in the main window's pass.
            ctx.request_repaint_of(ViewportId::ROOT);
            return;
        }
        let size = self.drag.take().map(|drag| drag.from_rect.size()).unwrap_or_default();
        match (drop, screen_pointer) {
            (Some((window, drop)), _) => {
                self.move_item(item, window, drop);
                self.save_soon();
            }
            (None, Some(position)) if outside && !browser => {
                self.detach(item, position, size);
            }
            _ => {}
        }
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    /// Terminals in the order Cmd+< and Cmd+> visit them: window by
    /// window, and in each left to right, a column top to bottom.
    pub(super) fn visiting_order(&self) -> Vec<PaneId> {
        let mut order = Vec::new();
        for window in std::iter::once(MAIN).chain(self.windows.iter().map(|window| window.key)) {
            let Some(frame) = self.frames.get(&window) else {
                continue;
            };
            let mut terminals = frame.terminals.clone();
            terminals.sort_by(|(_, a), (_, b)| {
                (a.left().round(), a.top().round())
                    .partial_cmp(&(b.left().round(), b.top().round()))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            order.extend(terminals.into_iter().map(|(id, _)| id));
        }
        order
    }

    /// Where the terminals of the window holding `id` were drawn.
    pub(super) fn terminal_rects_near(&self, id: PaneId) -> Vec<(PaneId, Rect)> {
        self.window_of(id)
            .and_then(|window| self.frames.get(&window))
            .map(|frame| frame.terminals.clone())
            .unwrap_or_default()
    }
}

/// The pointer as the system sees it, across every screen.
mod pointer {
    use eframe::egui::{Pos2, pos2};

    /// The pointer's position in screen points, top left of the main
    /// screen at the origin, and whether the primary button is down.
    #[cfg(target_os = "macos")]
    pub fn global() -> Option<(Pos2, bool)> {
        use std::ffi::c_void;

        #[repr(C)]
        struct CGPoint {
            x: f64,
            y: f64,
        }
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGEventCreate(source: *const c_void) -> *mut c_void;
            fn CGEventGetLocation(event: *const c_void) -> CGPoint;
            fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFRelease(object: *const c_void);
        }
        const COMBINED_SESSION_STATE: i32 = 0;
        const LEFT_BUTTON: u32 = 0;
        if cfg!(test) {
            // Tests drive the pointer themselves.
            return None;
        }
        // SAFETY: an event made from no source only carries the current
        // pointer state; it is released after reading.
        unsafe {
            let event = CGEventCreate(std::ptr::null());
            if event.is_null() {
                return None;
            }
            let location = CGEventGetLocation(event);
            CFRelease(event);
            let down = CGEventSourceButtonState(COMBINED_SESSION_STATE, LEFT_BUTTON);
            Some((pos2(location.x as f32, location.y as f32), down))
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn global() -> Option<(Pos2, bool)> {
        None
    }
}
