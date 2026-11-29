//! Menus placed among the terminals, and moving any of them by dragging.
//!
//! A menu is a leaf of the workspace's layout like a terminal pane is, so it
//! can sit beside, above or below anything else. Closing a menu hides its
//! leaf instead of removing it, which is how it comes back where it was.
//! Dragging a terminal's header or a menu's title bar moves that item; a
//! shaded area shows where it would land.

use eframe::egui::{
    Align, Align2, CursorIcon, FontId, Label, Layout, Pos2, Rect, Response, RichText, Sense,
    Ui, UiBuilder, pos2, vec2,
};

use super::layout::{Direction, Node, PaneId};
use super::state::SavedMenu;
use super::Workspace;
use crate::app::Menu;
use crate::theme::Palette;

/// Height of a menu's title bar.
const TITLE: f32 = 22.0;
/// Space between a menu's content and the edges of its place.
const MARGIN: f32 = 8.0;
/// How close to the edge of the whole area a drop goes along that edge
/// instead of beside the item under the pointer.
const EDGE_BAND: f32 = 24.0;
/// Share of the whole area an item dropped along its edge takes.
const EDGE_SHARE: f32 = 1.0 / 3.0;

/// A menu's place in the layout.
pub(super) struct Tile {
    pub id: PaneId,
    pub menu: Menu,
    /// Closed, but keeping its place.
    pub hidden: bool,
}

/// Where a menu's content goes this frame.
pub struct MenuArea {
    pub menu: Menu,
    pub rect: Rect,
}

/// What drawing a menu's frame produced.
pub(super) struct MenuFrame {
    /// The title bar, which the menu is dragged by.
    pub handle: Response,
    /// Where the content goes; `None` if there is no room for any.
    pub body: Option<Rect>,
    pub close: bool,
}

#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    /// The part of `rect` along this side taking `share` of it.
    fn part(self, rect: Rect, share: f32) -> Rect {
        let (width, height) = (rect.width() * share, rect.height() * share);
        match self {
            Self::Left => Rect::from_min_max(rect.min, pos2(rect.left() + width, rect.bottom())),
            Self::Right => Rect::from_min_max(pos2(rect.right() - width, rect.top()), rect.max),
            Self::Top => Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + height)),
            Self::Bottom => Rect::from_min_max(pos2(rect.left(), rect.bottom() - height), rect.max),
        }
    }

    /// How a split puts something on this side: its direction, and whether
    /// the newcomer is the first child.
    fn split(self) -> (Direction, bool) {
        match self {
            Self::Left => (Direction::Right, true),
            Self::Right => (Direction::Right, false),
            Self::Top => (Direction::Down, true),
            Self::Bottom => (Direction::Down, false),
        }
    }
}

pub(super) enum DropOn {
    /// Beside one item, sharing its space.
    Item(PaneId),
    /// Along an edge of the whole area.
    Whole,
}

/// Where a dragged item would land.
pub(super) struct Drop {
    on: DropOn,
    side: Side,
    /// The space it would take, for the mark.
    pub preview: Rect,
}

impl Workspace {
    pub fn menu_visible(&self, menu: Menu) -> bool {
        self.tiles
            .iter()
            .any(|tile| tile.menu == menu && !tile.hidden)
    }

    /// The menus on screen, in no particular order.
    pub fn visible_menus(&self) -> Vec<Menu> {
        self.tiles
            .iter()
            .filter(|tile| !tile.hidden)
            .map(|tile| tile.menu)
            .collect()
    }

    /// Shows `menu`: where it last was in this workspace, or, the first
    /// time, below the last menu showing, or else on the right taking
    /// `share` of the width.
    pub fn show_menu(&mut self, menu: Menu, share: f32) {
        self.save_soon();
        if let Some(tile) = self.tiles.iter_mut().find(|tile| tile.menu == menu) {
            tile.hidden = false;
            return;
        }
        let id = self.take_id();
        let split = self.take_id();
        let below = self.layout.as_ref().and_then(|layout| {
            layout.panes().into_iter().rev().find(|leaf| {
                self.tiles
                    .iter()
                    .any(|tile| tile.id == *leaf && !tile.hidden)
            })
        });
        let beside = |layout: Node| Node::Split {
            id: split,
            direction: Direction::Right,
            ratio: (1.0 - share).clamp(0.2, 0.85),
            first: Box::new(layout),
            second: Box::new(Node::Pane(id)),
        };
        self.layout = Some(match (self.layout.take(), below) {
            (Some(mut layout), Some(target)) => {
                layout.insert_beside(target, id, split, Direction::Down, false);
                layout
            }
            (Some(layout), None) => beside(layout),
            // No terminal yet: leave a place for one.
            (None, _) => beside(Node::Pane(self.take_id())),
        });
        self.tiles.push(Tile {
            id,
            menu,
            hidden: false,
        });
    }

    /// Closes `menu`. It keeps its place for the next time it is shown.
    pub fn hide_menu(&mut self, menu: Menu) {
        if let Some(tile) = self.tiles.iter_mut().find(|tile| tile.menu == menu) {
            tile.hidden = true;
            self.save_soon();
        }
    }

    /// Says which menu the selection is in, if any. That menu is marked, and
    /// the active terminal is not.
    pub fn set_selected_menu(&mut self, menu: Option<Menu>) {
        self.selected_menu = menu;
    }

    /// The menu drawn at `position` in `window` last frame, title bar
    /// included.
    pub fn menu_at(&self, window: u32, position: Pos2) -> Option<Menu> {
        self.frames
            .get(&window)?
            .menus
            .iter()
            .find(|(_, rect)| rect.contains(position))
            .map(|(menu, _)| *menu)
    }

    /// Whether a terminal was drawn at `position` in `window` last frame.
    pub fn terminal_at(&self, window: u32, position: Pos2) -> bool {
        self.frames.get(&window).is_some_and(|frame| {
            frame
                .terminals
                .iter()
                .any(|(_, rect)| rect.contains(position))
        })
    }

    /// Whether an item is being dragged to a new place.
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn is_terminal(&self, id: PaneId) -> bool {
        self.panes.iter().any(|pane| pane.id == id)
    }

    /// Terminals in layout order: the main window's, then each other
    /// window's.
    pub(super) fn terminal_order(&self) -> Vec<PaneId> {
        let mut order: Vec<PaneId> = self.all_layouts().flat_map(Node::panes).collect();
        order.retain(|id| self.is_terminal(*id));
        order
    }

    /// A leaf of `layout` that holds neither a terminal nor a menu: a place
    /// where a session can be started.
    pub(super) fn vacant_in(&self, layout: &Node) -> Option<PaneId> {
        layout.panes().into_iter().find(|id| {
            !self.is_terminal(*id) && !self.tiles.iter().any(|tile| tile.id == *id)
        })
    }

    /// Puts a newly started pane in the layout: in the empty place if there
    /// is one, otherwise on the left of everything.
    pub(super) fn place(&mut self, id: PaneId) {
        let vacant = self
            .layout
            .as_ref()
            .and_then(|layout| self.vacant_in(layout));
        self.layout = Some(match (self.layout.take(), vacant) {
            (Some(mut layout), Some(vacant)) => {
                layout.replace(vacant, id);
                layout
            }
            (Some(layout), None) => Node::Split {
                id: self.take_id(),
                direction: Direction::Right,
                ratio: 0.5,
                first: Box::new(Node::Pane(id)),
                second: Box::new(layout),
            },
            (None, _) => Node::Pane(id),
        });
    }

    /// With menus but no terminal, makes sure there is still an empty place
    /// to start a session in.
    pub(super) fn keep_a_place_for_a_terminal(&mut self) {
        let Some(layout) = &self.layout else {
            return;
        };
        if !self.panes.is_empty() || self.vacant_in(layout).is_some() {
            return;
        }
        let place = self.take_id();
        self.place(place);
    }

    /// The menus as a save records them.
    pub(super) fn saved_menus(&self) -> Vec<SavedMenu> {
        self.tiles
            .iter()
            .map(|tile| SavedMenu {
                id: tile.id,
                menu: tile.menu.key().to_owned(),
                hidden: tile.hidden,
            })
            .collect()
    }

    /// What to call an item while it is dragged.
    pub(super) fn item_title(&self, id: PaneId) -> String {
        if let Some(tile) = self.tiles.iter().find(|tile| tile.id == id) {
            return tile.menu.title().to_owned();
        }
        self.panes
            .iter()
            .find(|pane| pane.id == id)
            .and_then(|pane| pane.review.summary.clone())
            .unwrap_or_else(|| "Terminal".to_owned())
    }

    /// Whether `id` is the browser, which stays in the main window.
    pub(super) fn is_browser(&self, id: PaneId) -> bool {
        self.tiles
            .iter()
            .any(|tile| tile.id == id && tile.menu == Menu::Browser)
    }

    /// Takes item `id` out of wherever it is and puts it in `window` where
    /// `drop` says.
    pub(super) fn move_item(&mut self, id: PaneId, window: u32, drop: Drop) {
        let Some(from) = self.window_of(id) else {
            return;
        };
        let Some(source) = self.layout_of(from).cloned() else {
            return;
        };
        let rest = source.without(id);
        let base = if from == window {
            rest.clone()
        } else {
            self.layout_of(window).cloned()
        };
        // With nothing else there is nowhere to move to.
        let Some(mut base) = base else {
            return;
        };
        let split = self.take_id();
        let (direction, before) = drop.side.split();
        let placed = match drop.on {
            DropOn::Item(target) => {
                if !base.insert_beside(target, id, split, direction, before) {
                    return;
                }
                base
            }
            DropOn::Whole => {
                let moved = Box::new(Node::Pane(id));
                let rest = Box::new(base);
                let (ratio, first, second) = if before {
                    (EDGE_SHARE, moved, rest)
                } else {
                    (1.0 - EDGE_SHARE, rest, moved)
                };
                Node::Split {
                    id: split,
                    direction,
                    ratio,
                    first,
                    second,
                }
            }
        };
        if from != window {
            self.set_layout(from, rest);
        }
        self.set_layout(window, Some(placed));
        self.tidy_windows();
    }
}

/// Where an item dragged to `pointer` would land: along an edge of the whole
/// area when the pointer is close to one, otherwise on the nearest side of
/// the item under it. Nowhere while it is still over the item being dragged.
pub(super) fn drop_at(pointer: Pos2, area: Rect, rects: &[(PaneId, Rect)], dragged: PaneId) -> Option<Drop> {
    let nearest = |sides: [(Side, f32); 4]| {
        sides
            .into_iter()
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(side, distance)| (side, distance))
    };
    let &(target, rect) = rects.iter().find(|(_, rect)| rect.contains(pointer))?;
    if target == dragged {
        return None;
    }
    let (side, distance) = nearest([
        (Side::Left, pointer.x - area.left()),
        (Side::Right, area.right() - pointer.x),
        (Side::Top, pointer.y - area.top()),
        (Side::Bottom, area.bottom() - pointer.y),
    ])?;
    if distance < EDGE_BAND {
        return Some(Drop {
            on: DropOn::Whole,
            side,
            preview: side.part(area, EDGE_SHARE),
        });
    }
    let across = (pointer.x - rect.left()) / rect.width().max(1.0);
    let down = (pointer.y - rect.top()) / rect.height().max(1.0);
    let (side, _) = nearest([
        (Side::Left, across),
        (Side::Right, 1.0 - across),
        (Side::Top, down),
        (Side::Bottom, 1.0 - down),
    ])?;
    Some(Drop {
        on: DropOn::Item(target),
        side,
        preview: side.part(rect, 0.5),
    })
}

/// Draws a menu's background and title bar in `rect`, and says where its
/// content goes. `selected` marks it as a terminal pane is marked.
pub(super) fn menu_frame(
    ui: &mut Ui,
    id: PaneId,
    menu: Menu,
    rect: Rect,
    selected: bool,
) -> MenuFrame {
    let palette = Palette::for_ui(ui);
    ui.painter().rect_filled(rect, 0, palette.surface);
    let bar = Rect::from_min_size(rect.min, vec2(rect.width(), TITLE.min(rect.height())));
    // Under the bar's own widgets, so the close button still gets its click.
    let handle = ui.interact(
        bar,
        ui.scope_id().with(("grip", id)),
        Sense::click_and_drag(),
    );
    if handle.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }
    let mut bar_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(bar.shrink2(vec2(MARGIN, 0.0)))
            .id_salt(("menu-title", menu.title()))
            .layout(Layout::left_to_right(Align::Center)),
    );
    bar_ui.set_clip_rect(bar.intersect(ui.clip_rect()));
    let title = RichText::new(menu.title()).strong().color(palette.text);
    // Not selectable: a drag on the name moves the menu.
    bar_ui.add(Label::new(title).selectable(false));
    let mut close = false;
    bar_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let shortcut = ui.ctx().format_shortcut(&menu.shortcut());
        close = ui
            .small_button("×")
            .on_hover_text(format!("Close ({shortcut})"))
            .clicked();
    });
    if selected {
        let strip = Rect::from_min_size(rect.min, vec2(rect.width(), 2.0));
        ui.painter().rect_filled(strip, 0, palette.accent);
    }
    let body = Rect::from_min_max(
        pos2(rect.left() + MARGIN, bar.bottom()),
        pos2(rect.right() - MARGIN, rect.bottom() - MARGIN),
    );
    MenuFrame {
        handle,
        body: (body.width() > 1.0 && body.height() > 1.0).then_some(body),
        close,
    }
}

/// The label painted in place of a menu's content while something is being
/// dragged over it.
pub fn placeholder(ui: &Ui, rect: Rect, text: &str) {
    let palette = Palette::for_ui(ui);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(13.0),
        palette.text_secondary,
    );
}
