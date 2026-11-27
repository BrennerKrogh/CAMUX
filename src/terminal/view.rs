//! Draws a session's screen and turns keyboard and pointer input into
//! terminal input.

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::SelectionType;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::CursorShape;
use eframe::egui::text::LayoutJob;
use eframe::egui::{
    self, Align2, Color32, CursorIcon, Event, EventFilter, FontId, Key, PointerButton, Pos2, Rect,
    Response, Sense, Stroke, StrokeKind, TextFormat, Ui, Vec2, pos2, vec2,
};

use super::colors::{self, CellColors};
use super::{Session, box_drawing, keys};
use crate::theme::Palette;

const FONT_SIZE: f32 = 13.0;
/// Space between the edge of the view and the character grid.
const PADDING: f32 = 6.0;

/// Shows `session`, filling the available space.
pub fn show(ui: &mut Ui, session: &mut Session) -> Response {
    let palette = Palette::for_ui(ui);
    let font = FontId::monospace(FONT_SIZE);
    let cell = cell_size(ui, &font);

    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let grid = Rect::from_min_max(
        snap(ui, rect.min + Vec2::splat(PADDING)),
        rect.max - Vec2::splat(PADDING),
    );
    let columns = ((grid.width() / cell.x).floor() as usize).max(2);
    let lines = ((grid.height() / cell.y).floor() as usize).max(1);
    let pixels = ui.pixels_per_point();
    session.resize(
        columns,
        lines,
        ((cell.x * pixels) as u16, (cell.y * pixels) as u16),
    );
    session.poll(ui.ctx(), &palette);

    if response.clicked() || response.drag_started() {
        session.note_interaction();
    }
    if session.take_focus_request() || response.clicked() || response.drag_started() {
        response.request_focus();
    }
    let focused = response.has_focus();
    // A terminal in a window that is not frontmost does not have the keyboard.
    session.report_focus(focused && ui.input(|input| input.focused));
    if focused {
        // Keep Tab, arrows and Escape for the program instead of letting them
        // move keyboard focus.
        let filter = EventFilter {
            tab: true,
            horizontal_arrows: true,
            vertical_arrows: true,
            escape: true,
        };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, filter));
        handle_keyboard(ui, session);
    }
    handle_pointer(ui, session, &response, grid, cell);

    if ui.is_rect_visible(rect) {
        paint(ui, session, &palette, rect, grid, cell, &font, focused);
    }
    response
}

/// Width and height of one character cell, in whole pixels so that rows and
/// columns meet without seams.
fn cell_size(ui: &Ui, font: &FontId) -> Vec2 {
    let pixels = ui.pixels_per_point();
    let (width, height) = ui
        .ctx()
        .fonts_mut(|fonts| (fonts.glyph_width(font, 'M'), fonts.row_height(font)));
    vec2(
        (width * pixels).round().max(1.0) / pixels,
        (height * pixels).ceil().max(1.0) / pixels,
    )
}

fn snap(ui: &Ui, pos: Pos2) -> Pos2 {
    let pixels = ui.pixels_per_point();
    pos2(
        (pos.x * pixels).round() / pixels,
        (pos.y * pixels).round() / pixels,
    )
}

fn handle_keyboard(ui: &Ui, session: &mut Session) {
    let mode = session.mode();
    let events = ui.input(|input| input.events.clone());
    for event in events {
        match event {
            Event::Text(text) => session.type_bytes(text.into_bytes()),
            Event::Paste(text) => session.type_bytes(keys::paste_bytes(&text, mode)),
            Event::Copy => {
                if let Some(text) = session.selection_text() {
                    ui.ctx().copy_text(text);
                }
            }
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => match key {
                Key::PageUp if modifiers.shift => session.scroll(Scroll::PageUp),
                Key::PageDown if modifiers.shift => session.scroll(Scroll::PageDown),
                _ => {
                    if let Some(bytes) = keys::key_bytes(key, modifiers, mode) {
                        session.type_bytes(bytes);
                    }
                }
            },
            _ => {}
        }
    }
}

fn handle_pointer(ui: &Ui, session: &mut Session, response: &Response, grid: Rect, cell: Vec2) {
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Text);
        let scrolled = ui.input(|input| input.smooth_scroll_delta.y);
        if scrolled != 0.0
            && let Some(pointer) = response.hover_pos()
        {
            let (column, row, _) = cell_at(session, pointer, grid, cell);
            session.scroll_lines(scrolled / cell.y, (column, row));
        }
    }

    let Some(pointer) = response.interact_pointer_pos() else {
        return;
    };
    let (point, side) = point_at(session, pointer, grid, cell);

    if response.triple_clicked() {
        session.start_selection(SelectionType::Lines, point, side);
    } else if response.double_clicked() {
        session.start_selection(SelectionType::Semantic, point, side);
    } else if response.drag_started_by(PointerButton::Primary) {
        session.start_selection(SelectionType::Simple, point, side);
    } else if response.dragged_by(PointerButton::Primary) {
        session.extend_selection(point, side);
    } else if response.clicked() {
        session.clear_selection();
    }
}

/// The column and row on screen under `pos`, and which half of the cell it
/// is in.
fn cell_at(session: &Session, pos: Pos2, grid: Rect, cell: Vec2) -> (usize, usize, Side) {
    let x = ((pos.x - grid.left()) / cell.x).max(0.0);
    let y = ((pos.y - grid.top()) / cell.y).max(0.0);
    let column = (x as usize).min(session.size.columns - 1);
    let row = (y as usize).min(session.size.lines - 1);
    let side = if x.fract() < 0.5 {
        Side::Left
    } else {
        Side::Right
    };
    (column, row, side)
}

/// The grid position under `pos`, and which half of the cell it is in.
fn point_at(session: &Session, pos: Pos2, grid: Rect, cell: Vec2) -> (Point, Side) {
    let (column, row, side) = cell_at(session, pos, grid, cell);

    // Rows scrolled into view from history have negative line numbers.
    let offset = session.term.lock().grid().display_offset();
    let line = Line(row as i32 - offset as i32);
    (Point::new(line, Column(column)), side)
}

struct Glyph {
    /// The cell, or pair of cells for a wide character, the text belongs to.
    area: Rect,
    text: String,
    color: Color32,
    bold: bool,
    italic: bool,
}

#[expect(clippy::too_many_arguments)]
fn paint(
    ui: &Ui,
    session: &Session,
    palette: &Palette,
    rect: Rect,
    grid: Rect,
    cell: Vec2,
    font: &FontId,
    focused: bool,
) {
    let painter = ui.painter_at(rect);
    let cell_rect = |row: i32, column: usize, width: usize| {
        Rect::from_min_size(
            grid.min + vec2(column as f32 * cell.x, row as f32 * cell.y),
            vec2(width as f32 * cell.x, cell.y),
        )
    };

    let mut backgrounds: Vec<(Rect, Color32)> = Vec::new();
    let mut lines: Vec<(Pos2, Pos2, Color32)> = Vec::new();
    let mut glyphs: Vec<Glyph> = Vec::new();
    let cursor;

    {
        let term = session.term.lock();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;

        for indexed in content.display_iter {
            let flags = indexed.cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let row = indexed.point.line.0 + offset;
            let column = indexed.point.column.0;
            let width = if flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let area = cell_rect(row, column, width);

            let selected = content
                .selection
                .is_some_and(|selection| selection.contains(indexed.point));
            let CellColors {
                foreground,
                background,
            } = if selected {
                CellColors {
                    foreground: palette.on_accent,
                    background: Some(palette.accent),
                }
            } else {
                colors::cell_colors(indexed.cell, content.colors, palette)
            };

            if let Some(color) = background {
                // Extend the previous fill when it continues along the row.
                match backgrounds.last_mut() {
                    Some((last, last_color))
                        if *last_color == color
                            && last.top() == area.top()
                            && (last.right() - area.left()).abs() < 0.01 =>
                    {
                        last.max.x = area.right();
                    }
                    _ => backgrounds.push((area, color)),
                }
            }

            if flags.intersects(Flags::ALL_UNDERLINES) {
                let y = area.bottom() - 1.5;
                lines.push((pos2(area.left(), y), pos2(area.right(), y), foreground));
            }
            if flags.contains(Flags::STRIKEOUT) {
                let y = area.center().y;
                lines.push((pos2(area.left(), y), pos2(area.right(), y), foreground));
            }

            let character = indexed.cell.c;
            if character != ' ' && character != '\0' {
                let mut text = String::from(character);
                // Combining marks stored with the cell.
                text.extend(indexed.cell.zerowidth().into_iter().flatten());
                glyphs.push(Glyph {
                    area,
                    text,
                    color: foreground,
                    bold: flags.contains(Flags::BOLD),
                    italic: flags.contains(Flags::ITALIC),
                });
            }
        }

        // The cursor is only drawn on the live screen, not in history.
        cursor = (offset == 0 && content.cursor.shape != CursorShape::Hidden).then(|| {
            let point = content.cursor.point;
            let character = term.grid()[point].c;
            (content.cursor.shape, point, character)
        });
    }

    for (area, color) in backgrounds {
        painter.rect_filled(area, 0, color);
    }
    for glyph in &glyphs {
        paint_glyph(ui, &painter, font, glyph);
    }
    for (from, to, color) in lines {
        painter.line_segment([from, to], Stroke::new(1.0, color));
    }

    if let Some((shape, point, character)) = cursor {
        let area = cell_rect(point.line.0, point.column.0, 1);
        let color = palette.text;
        match shape {
            _ if !focused => {
                painter.rect_stroke(area, 0, Stroke::new(1.0, color), StrokeKind::Inside);
            }
            CursorShape::Beam => {
                painter.rect_filled(area.with_max_x(area.left() + 2.0), 0, color);
            }
            CursorShape::Underline => {
                painter.rect_filled(area.with_min_y(area.bottom() - 2.0), 0, color);
            }
            CursorShape::HollowBlock => {
                painter.rect_stroke(area, 0, Stroke::new(1.0, color), StrokeKind::Inside);
            }
            _ => {
                painter.rect_filled(area, 0, color);
                if character != ' ' && character != '\0' {
                    let glyph = Glyph {
                        area,
                        text: character.to_string(),
                        color: palette.plane,
                        bold: false,
                        italic: false,
                    };
                    paint_glyph(ui, &painter, font, &glyph);
                }
            }
        }
    }
}

/// Draws one cell's text at the cell's top-left corner. Each cell is placed
/// on its own so characters stay on the grid whatever font supplies them.
fn paint_glyph(ui: &Ui, painter: &egui::Painter, font: &FontId, glyph: &Glyph) {
    let pixels = ui.pixels_per_point();
    let mut characters = glyph.text.chars();
    if let (Some(character), None) = (characters.next(), characters.next())
        && box_drawing::paint(painter, character, glyph.area, glyph.color, pixels)
    {
        return;
    }

    let draw = |pos: Pos2| {
        if glyph.italic {
            let format = TextFormat {
                font_id: font.clone(),
                color: glyph.color,
                italics: true,
                ..Default::default()
            };
            let job = LayoutJob::single_section(glyph.text.clone(), format);
            let galley = ui.ctx().fonts_mut(|fonts| fonts.layout_job(job));
            painter.galley(pos, galley, glyph.color);
        } else {
            painter.text(
                pos,
                Align2::LEFT_TOP,
                &glyph.text,
                font.clone(),
                glyph.color,
            );
        }
    };
    draw(glyph.area.min);
    if glyph.bold {
        // The bundled font has no bold weight; a second strike one pixel to
        // the right thickens the strokes.
        draw(glyph.area.min + vec2(1.0 / pixels, 0.0));
    }
}
