//! Chart marks drawn with the egui painter.

use eframe::egui::epaint::Mesh;
use eframe::egui::{
    Color32, CornerRadius, Pos2, Rect, RichText, Sense, Shape, Stroke, Ui, pos2, vec2,
};

use crate::theme::Palette;

/// Gap in the surface color between touching marks.
const GAP: f32 = 2.0;
const MARKER_RADIUS: f32 = 4.0;
const MARKER_RING: f32 = 2.0;

pub struct Line<'a> {
    pub name: &'a str,
    /// Oldest first.
    pub values: &'a [f32],
    pub color: Color32,
}

/// Trend of one or more series on a shared vertical scale. The newest sample
/// sits at the right edge; hovering shows the values at that point in time.
pub struct Sparkline<'a> {
    pub lines: &'a [Line<'a>],
    /// Value at the top of the plot. Larger values are clamped.
    pub y_max: f32,
    /// Number of samples that span the full width.
    pub capacity: usize,
    pub seconds_per_sample: u64,
    pub height: f32,
    /// Shade the area under each line. Leave off when lines overlap.
    pub fill: bool,
}

impl Sparkline<'_> {
    pub fn show(&self, ui: &mut Ui, palette: &Palette, format_value: impl Fn(f32) -> String) {
        let size = vec2(ui.available_width(), self.height);
        let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let painter = ui.painter_at(rect);

        // Inset so the end marker and its ring are never clipped.
        let inset = MARKER_RADIUS + MARKER_RING;
        let plot = Rect::from_min_max(
            pos2(rect.left(), rect.top() + inset),
            pos2(rect.right() - inset, rect.bottom() - 1.0),
        );
        let step = plot.width() / (self.capacity.max(2) - 1) as f32;
        let y_max = self.y_max.max(f32::MIN_POSITIVE);
        let visible = |line: &Line<'_>| -> Vec<f32> {
            let start = line.values.len().saturating_sub(self.capacity);
            line.values[start..].to_vec()
        };
        let position = |values: &[f32], index: usize| -> Pos2 {
            let from_newest = (values.len() - 1 - index) as f32;
            let height = (values[index] / y_max).clamp(0.0, 1.0) * plot.height();
            pos2(plot.right() - from_newest * step, plot.bottom() - height)
        };

        painter.hline(rect.x_range(), plot.bottom(), Stroke::new(1.0, palette.baseline));

        let series: Vec<(Vec<f32>, Vec<Pos2>, Color32)> = self
            .lines
            .iter()
            .map(|line| {
                let values = visible(line);
                let points = (0..values.len()).map(|i| position(&values, i)).collect();
                (values, points, line.color)
            })
            .collect();

        for (_, points, color) in &series {
            if points.len() < 2 {
                continue;
            }
            if self.fill {
                painter.add(area_under(points, plot.bottom(), color.gamma_multiply(0.12)));
            }
            painter.line(points.clone(), Stroke::new(2.0, *color));
        }

        let marker = |center: Pos2, color: Color32| {
            painter.circle_filled(center, MARKER_RADIUS + MARKER_RING, palette.surface);
            painter.circle_filled(center, MARKER_RADIUS, color);
        };

        // Which sample the pointer is over, counted back from the newest.
        let hovered = response.hover_pos().map(|pointer| {
            let slots = ((plot.right() - pointer.x) / step).round().max(0.0) as usize;
            slots.min(self.capacity.saturating_sub(1))
        });

        match hovered {
            Some(back) => {
                let x = plot.right() - back as f32 * step;
                painter.vline(x, plot.y_range(), Stroke::new(1.0, palette.baseline));
                for (values, points, color) in &series {
                    if let Some(index) = values.len().checked_sub(back + 1) {
                        marker(points[index], *color);
                    }
                }
            }
            None => {
                for (_, points, color) in &series {
                    if let Some(newest) = points.last() {
                        marker(*newest, *color);
                    }
                }
            }
        }

        if let Some(back) = hovered {
            let when = match back as u64 * self.seconds_per_sample {
                0 => "Now".to_owned(),
                seconds => format!("{seconds} s ago"),
            };
            response.on_hover_ui_at_pointer(|ui| {
                ui.label(RichText::new(when).size(11.0).color(palette.text_secondary));
                for (line, (values, _, _)) in self.lines.iter().zip(&series) {
                    let Some(index) = values.len().checked_sub(back + 1) else {
                        continue;
                    };
                    ui.horizontal(|ui| {
                        swatch(ui, line.color);
                        ui.label(RichText::new(line.name).color(palette.text_secondary));
                        ui.label(RichText::new(format_value(values[index])).color(palette.text));
                    });
                }
            });
        }
    }
}

fn area_under(points: &[Pos2], baseline_y: f32, color: Color32) -> Shape {
    let mut mesh = Mesh::default();
    for (i, point) in points.iter().enumerate() {
        mesh.colored_vertex(*point, color);
        mesh.colored_vertex(pos2(point.x, baseline_y), color);
        if i > 0 {
            let base = (i as u32 - 1) * 2;
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base + 1, base + 2, base + 3);
        }
    }
    Shape::mesh(mesh)
}

/// Small color key shown beside a series or segment name.
pub fn swatch(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
    ui.painter().rect_filled(rect, 2, color);
}

/// One thin column per value (0.0..=1.0), all on the same 0 to 100% scale.
pub fn usage_columns(
    ui: &mut Ui,
    palette: &Palette,
    values: &[f32],
    height: f32,
    tooltip: impl Fn(usize, f32) -> String,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    if values.is_empty() || !ui.is_rect_visible(rect) {
        return;
    }
    let count = values.len() as f32;
    let width = ((rect.width() - GAP * (count - 1.0)) / count).clamp(1.0, 24.0);
    let radius = (width / 2.0).min(4.0);
    let rounded_top = CornerRadius {
        nw: radius as u8,
        ne: radius as u8,
        sw: 0,
        se: 0,
    };
    let color = palette.series[0];
    let track = color.gamma_multiply(0.16);
    let painter = ui.painter_at(rect);

    for (index, &value) in values.iter().enumerate() {
        let left = rect.left() + index as f32 * (width + GAP);
        let slot = Rect::from_min_size(pos2(left, rect.top()), vec2(width, height));
        painter.rect_filled(slot, rounded_top, track);

        let value = value.clamp(0.0, 1.0);
        if value > 0.0 {
            let filled = (value * height).max(1.0);
            let bar = Rect::from_min_max(pos2(left, slot.bottom() - filled), slot.max);
            let corners = if filled >= radius * 2.0 {
                rounded_top
            } else {
                CornerRadius::ZERO
            };
            painter.rect_filled(bar, corners, color);
        }

        ui.interact(
            slot.expand2(vec2(GAP / 2.0, 0.0)),
            ui.scope_id().with(("usage_column", index)),
            Sense::hover(),
        )
        .on_hover_text_at_pointer(tooltip(index, value));
    }
}

pub struct Segment<'a> {
    pub name: &'a str,
    pub value: u64,
    pub color: Color32,
}

/// Thin bar showing how one whole splits into parts. Whatever the segments do
/// not cover stays as empty track, described by `remainder_name` on hover.
pub fn segmented_bar(
    ui: &mut Ui,
    palette: &Palette,
    segments: &[Segment<'_>],
    total: u64,
    remainder_name: &str,
    format_value: impl Fn(u64) -> String,
) {
    const HEIGHT: f32 = 6.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
    if total == 0 || !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, HEIGHT / 2.0, palette.grid);

    let describe = |name: &str, value: u64| {
        let share = value as f64 / total as f64 * 100.0;
        format!("{name}: {} ({share:.0}%)", format_value(value))
    };
    // Taller than the bar so it is easy to hit.
    let hit_area = |x_min: f32, x_max: f32| {
        Rect::from_min_max(pos2(x_min, rect.top() - 6.0), pos2(x_max, rect.bottom() + 6.0))
    };

    let mut left = rect.left();
    let mut covered = 0u64;
    for (index, segment) in segments.iter().enumerate() {
        if segment.value == 0 {
            continue;
        }
        covered += segment.value;
        let width = (segment.value as f64 / total as f64) as f32 * rect.width();
        let right = (left + width).min(rect.right());
        let mark = Rect::from_min_max(
            pos2(left, rect.top()),
            pos2((right - GAP).max(left + 1.0), rect.bottom()),
        );
        painter.rect_filled(mark, (mark.width() / 2.0).min(HEIGHT / 2.0), segment.color);
        ui.interact(
            hit_area(left, right),
            ui.scope_id().with(("segment", index)),
            Sense::hover(),
        )
        .on_hover_text_at_pointer(describe(segment.name, segment.value));
        left = right;
    }

    if left < rect.right() {
        ui.interact(
            hit_area(left, rect.right()),
            ui.scope_id().with("segment_remainder"),
            Sense::hover(),
        )
        .on_hover_text_at_pointer(describe(remainder_name, total.saturating_sub(covered)));
    }
}

#[derive(Clone, Copy)]
pub enum StatusShape {
    Circle,
    Triangle,
    Diamond,
}

/// Status mark. The shape differs per state so the state never depends on
/// color alone; always pair it with a text label.
pub fn status_icon(ui: &mut Ui, shape: StatusShape, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    let center = rect.center();
    let r = 5.0;
    let painter = ui.painter();
    match shape {
        StatusShape::Circle => {
            painter.circle_filled(center, r, color);
        }
        StatusShape::Triangle => {
            let points = vec![
                pos2(center.x, center.y - r),
                pos2(center.x + r, center.y + r * 0.8),
                pos2(center.x - r, center.y + r * 0.8),
            ];
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }
        StatusShape::Diamond => {
            let points = vec![
                pos2(center.x, center.y - r),
                pos2(center.x + r, center.y),
                pos2(center.x, center.y + r),
                pos2(center.x - r, center.y),
            ];
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }
    }
}

/// Rounds a scale maximum up to 1, 2 or 5 times a power of ten.
pub fn nice_ceiling(value: f32, floor: f32) -> f32 {
    let value = value.max(floor).max(f32::MIN_POSITIVE);
    let magnitude = 10f32.powf(value.log10().floor());
    let normalized = value / magnitude;
    let step = if normalized <= 1.0 {
        1.0
    } else if normalized <= 2.0 {
        2.0
    } else if normalized <= 5.0 {
        5.0
    } else {
        10.0
    };
    step * magnitude
}

#[cfg(test)]
mod tests {
    use super::nice_ceiling;

    #[test]
    fn nice_ceiling_rounds_up_to_1_2_5() {
        assert_eq!(nice_ceiling(0.0, 10_000.0), 10_000.0);
        assert_eq!(nice_ceiling(12_000.0, 10_000.0), 20_000.0);
        assert_eq!(nice_ceiling(20_000.0, 10_000.0), 20_000.0);
        assert_eq!(nice_ceiling(340_000.0, 10_000.0), 500_000.0);
        assert_eq!(nice_ceiling(6_000_000.0, 10_000.0), 10_000_000.0);
    }
}
