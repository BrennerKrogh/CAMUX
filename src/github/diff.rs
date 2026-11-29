//! A file's changes drawn the way GitHub's unified diff view draws them:
//! old and new line numbers, added lines on green, removed lines on red.

use eframe::egui::{self, Color32, FontId, Rect, Sense, Ui, pos2, vec2};

use crate::theme::Palette;

/// Rows shown before "Show more" for a long diff.
const FIRST_ROWS: usize = 400;
/// Rows each "Show more" adds.
const MORE_ROWS: usize = 1000;

pub enum Row {
    /// `@@ -12,7 +12,9 @@ fn name` — where the next lines come from.
    Hunk(String),
    Context { old: u32, new: u32, text: String },
    Added { new: u32, text: String },
    Removed { old: u32, text: String },
    /// "\ No newline at end of file".
    Note(String),
}

/// Rows of a GitHub `patch` (a unified diff without file headers).
pub fn parse(patch: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    let (mut old, mut new) = (0u32, 0u32);
    for line in patch.lines() {
        if let Some(header) = line.strip_prefix("@@") {
            if let Some((start_old, start_new)) = hunk_starts(header) {
                old = start_old;
                new = start_new;
            }
            rows.push(Row::Hunk(line.to_owned()));
            continue;
        }
        let (marker, text) = match line.char_indices().nth(1) {
            Some((index, _)) => (&line[..index], &line[index..]),
            None => (line, ""),
        };
        let text = text.replace('\t', "    ");
        match marker {
            "+" => {
                rows.push(Row::Added { new, text });
                new += 1;
            }
            "-" => {
                rows.push(Row::Removed { old, text });
                old += 1;
            }
            "\\" => rows.push(Row::Note(line.trim_start_matches('\\').trim().to_owned())),
            _ => {
                rows.push(Row::Context { old, new, text });
                old += 1;
                new += 1;
            }
        }
    }
    rows
}

/// First old and new line numbers from the rest of `@@ -a,b +c,d @@`.
fn hunk_starts(header: &str) -> Option<(u32, u32)> {
    let mut parts = header.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let start = |range: &str| range.split(',').next()?.parse().ok();
    Some((start(old)?, start(new)?))
}

/// Draws `rows`; long lines scroll sideways inside the diff.
pub fn show(ui: &mut Ui, rows: &[Row], id: egui::Id) {
    show_with_inserts(ui, rows, id, &[], &mut |_, _| {});
}

/// The row showing `line` of the new file (`new_side`) or of the old one.
/// Review comments are attached to such a line.
pub fn row_for_line(rows: &[Row], new_side: bool, line: u32) -> Option<usize> {
    rows.iter().position(|row| match (row, new_side) {
        (Row::Context { new, .. } | Row::Added { new, .. }, true) => *new == line,
        (Row::Context { old, .. } | Row::Removed { old, .. }, false) => *old == line,
        _ => false,
    })
}

/// Like [`show`], with `insert(ui, index)` drawn full width right after
/// each row index in `after` (for review comments on that line).
pub fn show_with_inserts(
    ui: &mut Ui,
    rows: &[Row],
    id: egui::Id,
    after: &[usize],
    insert: &mut dyn FnMut(&mut Ui, usize),
) {
    let palette = Palette::for_ui(ui);
    let font = FontId::monospace(12.0);
    let row_height = ui.fonts_mut(|fonts| fonts.row_height(&font)) + 3.0;
    let char_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));

    let limit_id = id.with("rows");
    let limit = ui
        .data(|data| data.get_temp::<usize>(limit_id))
        .unwrap_or(FIRST_ROWS);
    let shown = &rows[..rows.len().min(limit)];

    let largest = shown
        .iter()
        .map(|row| match row {
            Row::Context { old, new, .. } => (*old).max(*new),
            Row::Added { new, .. } => *new,
            Row::Removed { old, .. } => *old,
            _ => 0,
        })
        .max()
        .unwrap_or(0);
    let digits = largest.max(1).to_string().len().max(3) as f32;
    let number_width = digits * char_width + 12.0;
    let marker_width = char_width * 2.0;
    let gutter = number_width * 2.0 + marker_width;

    let galleys: Vec<_> = shown
        .iter()
        .map(|row| {
            let (text, color) = match row {
                Row::Hunk(text) => (text.as_str(), palette.text_secondary),
                Row::Note(text) => (text.as_str(), palette.text_secondary),
                Row::Context { text, .. } | Row::Added { text, .. } | Row::Removed { text, .. } => {
                    (text.as_str(), palette.text)
                }
            };
            ui.painter()
                .layout_no_wrap(text.to_owned(), font.clone(), color)
        })
        .collect();
    let widest = galleys
        .iter()
        .map(|galley| galley.size().x)
        .fold(0.0, f32::max);

    let added_fill = palette.good.gamma_multiply(0.16);
    let removed_fill = palette.critical.gamma_multiply(0.16);
    let added_gutter = palette.good.gamma_multiply(0.28);
    let removed_gutter = palette.critical.gamma_multiply(0.28);
    let hunk_fill = palette.accent.gamma_multiply(0.10);

    // The diff is drawn in pieces, split after each row that has something
    // inserted below it; each piece scrolls sideways on its own.
    let mut breaks: Vec<usize> = after
        .iter()
        .copied()
        .filter(|index| *index < shown.len())
        .collect();
    breaks.sort_unstable();
    breaks.dedup();
    let mut galleys = galleys.into_iter();
    let mut start = 0;
    let mut pieces = Vec::new();
    for end in breaks.iter().map(|index| index + 1).chain([shown.len()]) {
        if end > start {
            pieces.push((start, end));
        }
        start = end;
    }
    for (start, end) in pieces {
        let piece_galleys: Vec<_> = galleys.by_ref().take(end - start).collect();
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, palette.baseline))
        .corner_radius(4)
        .show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt(id.with(("scroll", start)))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let width = ui.available_width().max(gutter + widest + 16.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (row, galley) in shown[start..end].iter().zip(piece_galleys) {
                        let (rect, _) =
                            ui.allocate_exact_size(vec2(width, row_height), Sense::hover());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let painter = ui.painter();
                        let gutter_rect =
                            Rect::from_min_size(rect.min, vec2(number_width * 2.0, row_height));
                        let (fill, gutter_fill, marker, old, new) = match row {
                            Row::Hunk(_) => (hunk_fill, hunk_fill, "", None, None),
                            Row::Note(_) => (Color32::TRANSPARENT, Color32::TRANSPARENT, "", None, None),
                            Row::Context { old, new, .. } => (
                                Color32::TRANSPARENT,
                                Color32::TRANSPARENT,
                                "",
                                Some(*old),
                                Some(*new),
                            ),
                            Row::Added { new, .. } => {
                                (added_fill, added_gutter, "+", None, Some(*new))
                            }
                            Row::Removed { old, .. } => {
                                (removed_fill, removed_gutter, "-", Some(*old), None)
                            }
                        };
                        painter.rect_filled(rect, 0, fill);
                        painter.rect_filled(gutter_rect, 0, gutter_fill);
                        let number = |value: Option<u32>, right: f32| {
                            if let Some(value) = value {
                                painter.text(
                                    pos2(right - 6.0, rect.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    value.to_string(),
                                    font.clone(),
                                    palette.text_secondary,
                                );
                            }
                        };
                        number(old, rect.left() + number_width);
                        number(new, rect.left() + number_width * 2.0);
                        let marker_color = match row {
                            Row::Added { .. } => palette.good,
                            _ => palette.critical,
                        };
                        if !marker.is_empty() {
                            painter.text(
                                pos2(rect.left() + number_width * 2.0 + 4.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                marker,
                                font.clone(),
                                marker_color,
                            );
                        }
                        let text_left = match row {
                            Row::Hunk(_) | Row::Note(_) => rect.left() + number_width * 2.0 + 4.0,
                            _ => rect.left() + gutter,
                        };
                        let top = rect.center().y - galley.size().y / 2.0;
                        painter.galley(pos2(text_left, top), galley, palette.text);
                    }
                });
        });
        if breaks.contains(&(end - 1)) {
            ui.add_space(4.0);
            insert(ui, end - 1);
            ui.add_space(4.0);
        }
    }

    if rows.len() > shown.len() {
        let left = rows.len() - shown.len();
        ui.add_space(4.0);
        let more = left.min(MORE_ROWS);
        let label = if more == left {
            format!("Show the remaining {left} lines")
        } else {
            format!("Show {more} more lines ({left} hidden)")
        };
        if ui.button(label).clicked() {
            ui.data_mut(|data| data.insert_temp(limit_id, limit + more));
        }
    }
}

/// GitHub's five-square summary of a file's additions against deletions.
pub fn change_squares(ui: &mut Ui, additions: u64, deletions: u64) {
    let palette = Palette::for_ui(ui);
    let total = additions + deletions;
    let (green, red) = if total == 0 {
        (0, 0)
    } else {
        let green = ((additions as f64 / total as f64) * 5.0).round() as usize;
        let red = (5 - green).min(if deletions > 0 { 5 } else { 0 });
        (green.min(5), red)
    };
    let size = 7.0;
    let (rect, _) = ui.allocate_exact_size(vec2(5.0 * (size + 1.5), size), Sense::hover());
    for index in 0..5 {
        let square = Rect::from_min_size(
            pos2(rect.left() + index as f32 * (size + 1.5), rect.top()),
            vec2(size, size),
        );
        let color = if index < green {
            palette.good
        } else if index < green + red {
            palette.critical
        } else {
            palette.grid
        };
        ui.painter().rect_filled(square, 1, color);
    }
}
