//! Draws box-drawing and block characters as shapes instead of font glyphs.
//!
//! Font glyphs for these rarely fill the cell exactly, which leaves gaps
//! between neighbouring cells. Shapes sized to the cell always join up.

use eframe::egui::epaint::QuadraticBezierShape;
use eframe::egui::{Color32, Painter, Rect, Stroke, pos2};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Weight {
    #[default]
    None,
    Light,
    Heavy,
}

/// The line segments running from the centre of a cell to its edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Arms {
    up: Weight,
    down: Weight,
    left: Weight,
    right: Weight,
    /// Join the two arms with a curve instead of a corner.
    rounded: bool,
}

/// Draws `character` into `cell` if it is a box-drawing or block character
/// this module knows. Returns false if the caller should use the font.
pub fn paint(
    painter: &Painter,
    character: char,
    cell: Rect,
    color: Color32,
    pixels_per_point: f32,
) -> bool {
    if let Some(blocks) = blocks(character) {
        for block in blocks.rects {
            painter.rect_filled(block.within(cell, pixels_per_point), 0, color);
        }
        if let Some(opacity) = blocks.shade {
            painter.rect_filled(cell, 0, color.gamma_multiply(opacity));
        }
        return true;
    }
    if let Some(lines) = double_line(character) {
        paint_double_line(painter, lines, cell, color, pixels_per_point);
        return true;
    }
    if let Some(arms) = arms(character) {
        paint_arms(painter, arms, cell, color, pixels_per_point);
        return true;
    }
    false
}

fn arms(character: char) -> Option<Arms> {
    use Weight::{Heavy as H, Light as L, None as N};
    let arms = |up, down, left, right| Arms {
        up,
        down,
        left,
        right,
        rounded: false,
    };
    Some(match character {
        // Dashed lines are drawn solid.
        '─' | '┄' | '┈' | '╌' => arms(N, N, L, L),
        '━' | '┅' | '┉' | '╍' => arms(N, N, H, H),
        '│' | '┆' | '┊' | '╎' => arms(L, L, N, N),
        '┃' | '┇' | '┋' | '╏' => arms(H, H, N, N),
        '┌' => arms(N, L, N, L),
        '┐' => arms(N, L, L, N),
        '└' => arms(L, N, N, L),
        '┘' => arms(L, N, L, N),
        '├' => arms(L, L, N, L),
        '┤' => arms(L, L, L, N),
        '┬' => arms(N, L, L, L),
        '┴' => arms(L, N, L, L),
        '┼' => arms(L, L, L, L),
        '┏' => arms(N, H, N, H),
        '┓' => arms(N, H, H, N),
        '┗' => arms(H, N, N, H),
        '┛' => arms(H, N, H, N),
        '┣' => arms(H, H, N, H),
        '┫' => arms(H, H, H, N),
        '┳' => arms(N, H, H, H),
        '┻' => arms(H, N, H, H),
        '╋' => arms(H, H, H, H),
        // Double-line corners and junctions are drawn heavy.
        '╔' => arms(N, H, N, H),
        '╗' => arms(N, H, H, N),
        '╚' => arms(H, N, N, H),
        '╝' => arms(H, N, H, N),
        '╠' => arms(H, H, N, H),
        '╣' => arms(H, H, H, N),
        '╦' => arms(N, H, H, H),
        '╩' => arms(H, N, H, H),
        '╬' => arms(H, H, H, H),
        '╴' => arms(N, N, L, N),
        '╵' => arms(L, N, N, N),
        '╶' => arms(N, N, N, L),
        '╷' => arms(N, L, N, N),
        '╸' => arms(N, N, H, N),
        '╹' => arms(H, N, N, N),
        '╺' => arms(N, N, N, H),
        '╻' => arms(N, H, N, N),
        '╭' => Arms {
            rounded: true,
            ..arms(N, L, N, L)
        },
        '╮' => Arms {
            rounded: true,
            ..arms(N, L, L, N)
        },
        '╯' => Arms {
            rounded: true,
            ..arms(L, N, L, N)
        },
        '╰' => Arms {
            rounded: true,
            ..arms(L, N, N, L)
        },
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DoubleLine {
    Horizontal,
    Vertical,
}

fn double_line(character: char) -> Option<DoubleLine> {
    match character {
        '═' => Some(DoubleLine::Horizontal),
        '║' => Some(DoubleLine::Vertical),
        _ => None,
    }
}

/// Thickness of a light line, in physical pixels.
fn light_pixels(cell: Rect, pixels_per_point: f32) -> f32 {
    (cell.width() * pixels_per_point / 8.0).round().max(1.0)
}

/// A coordinate near `center` such that a line `thickness` pixels wide,
/// centred on it, covers whole pixels. Both are in physical pixels.
fn line_center(center: f32, thickness: f32) -> f32 {
    if thickness as i32 % 2 == 0 {
        center.round()
    } else {
        center.floor() + 0.5
    }
}

fn paint_arms(painter: &Painter, arms: Arms, cell: Rect, color: Color32, pixels_per_point: f32) {
    let light = light_pixels(cell, pixels_per_point);
    let pixels = |weight: Weight| match weight {
        Weight::None => 0.0,
        Weight::Light => light,
        Weight::Heavy => light * 2.0,
    };
    // Lines of either weight share one centre so they join across cells.
    let center_x = line_center(cell.center().x * pixels_per_point, light) / pixels_per_point;
    let center_y = line_center(cell.center().y * pixels_per_point, light) / pixels_per_point;
    let half = |weight: Weight| pixels(weight) / 2.0 / pixels_per_point;

    if arms.rounded {
        paint_rounded(painter, arms, cell, color, center_x, center_y, half(Weight::Light) * 2.0);
        return;
    }

    // Each arm reaches just past the centre so corners are filled.
    let reach_x = half(arms.up).max(half(arms.down));
    let reach_y = half(arms.left).max(half(arms.right));
    let fill = |rect: Rect| {
        painter.rect_filled(rect, 0, color);
    };
    if arms.left != Weight::None {
        let h = half(arms.left);
        fill(Rect::from_min_max(
            pos2(cell.left(), center_y - h),
            pos2(center_x + reach_x, center_y + h),
        ));
    }
    if arms.right != Weight::None {
        let h = half(arms.right);
        fill(Rect::from_min_max(
            pos2(center_x - reach_x, center_y - h),
            pos2(cell.right(), center_y + h),
        ));
    }
    if arms.up != Weight::None {
        let h = half(arms.up);
        fill(Rect::from_min_max(
            pos2(center_x - h, cell.top()),
            pos2(center_x + h, center_y + reach_y),
        ));
    }
    if arms.down != Weight::None {
        let h = half(arms.down);
        fill(Rect::from_min_max(
            pos2(center_x - h, center_y - reach_y),
            pos2(center_x + h, cell.bottom()),
        ));
    }
}

/// A corner whose two arms are joined by a quarter curve.
fn paint_rounded(
    painter: &Painter,
    arms: Arms,
    cell: Rect,
    color: Color32,
    center_x: f32,
    center_y: f32,
    thickness: f32,
) {
    let radius = cell.width().min(cell.height()) / 2.0;
    let vertical_edge = if arms.up != Weight::None {
        cell.top()
    } else {
        cell.bottom()
    };
    let horizontal_edge = if arms.left != Weight::None {
        cell.left()
    } else {
        cell.right()
    };
    // Where the straight parts hand over to the curve.
    let curve_start = pos2(center_x, center_y + radius * (vertical_edge - center_y).signum());
    let curve_end = pos2(center_x + radius * (horizontal_edge - center_x).signum(), center_y);
    let stroke = Stroke::new(thickness, color);

    painter.line_segment([pos2(center_x, vertical_edge), curve_start], stroke);
    painter.add(QuadraticBezierShape::from_points_stroke(
        [curve_start, pos2(center_x, center_y), curve_end],
        false,
        Color32::TRANSPARENT,
        stroke,
    ));
    painter.line_segment([curve_end, pos2(horizontal_edge, center_y)], stroke);
}

fn paint_double_line(
    painter: &Painter,
    line: DoubleLine,
    cell: Rect,
    color: Color32,
    pixels_per_point: f32,
) {
    let thickness = light_pixels(cell, pixels_per_point) / pixels_per_point;
    // The two lines sit one line-width either side of the centre.
    let offset = thickness * 1.5;
    for side in [-1.0, 1.0] {
        let rect = match line {
            DoubleLine::Horizontal => {
                let y = cell.center().y + side * offset;
                Rect::from_min_max(
                    pos2(cell.left(), y - thickness / 2.0),
                    pos2(cell.right(), y + thickness / 2.0),
                )
            }
            DoubleLine::Vertical => {
                let x = cell.center().x + side * offset;
                Rect::from_min_max(
                    pos2(x - thickness / 2.0, cell.top()),
                    pos2(x + thickness / 2.0, cell.bottom()),
                )
            }
        };
        painter.rect_filled(rect, 0, color);
    }
}

/// A part of a cell, as fractions of its width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Block {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Block {
    const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// This part of `cell`, with inner edges on whole pixels.
    fn within(self, cell: Rect, pixels_per_point: f32) -> Rect {
        let snap = |value: f32| (value * pixels_per_point).round() / pixels_per_point;
        let x = |fraction: f32| snap(cell.left() + cell.width() * fraction);
        let y = |fraction: f32| snap(cell.top() + cell.height() * fraction);
        Rect::from_min_max(pos2(x(self.left), y(self.top)), pos2(x(self.right), y(self.bottom)))
    }
}

#[derive(Debug, Default, PartialEq)]
struct Blocks {
    rects: Vec<Block>,
    /// Fill the whole cell at this opacity (the shade characters).
    shade: Option<f32>,
}

/// The block elements, U+2580 to U+259F.
fn blocks(character: char) -> Option<Blocks> {
    const UPPER_LEFT: Block = Block::new(0.0, 0.0, 0.5, 0.5);
    const UPPER_RIGHT: Block = Block::new(0.5, 0.0, 1.0, 0.5);
    const LOWER_LEFT: Block = Block::new(0.0, 0.5, 0.5, 1.0);
    const LOWER_RIGHT: Block = Block::new(0.5, 0.5, 1.0, 1.0);

    let code = character as u32;
    let rects = match character {
        '▀' => vec![Block::new(0.0, 0.0, 1.0, 0.5)],
        // Lower one eighth up to the full block.
        '▁'..='█' => {
            let eighths = (code - 0x2580) as f32;
            vec![Block::new(0.0, 1.0 - eighths / 8.0, 1.0, 1.0)]
        }
        // Left seven eighths down to one eighth.
        '▉'..='▏' => {
            let eighths = (0x2590 - code) as f32;
            vec![Block::new(0.0, 0.0, eighths / 8.0, 1.0)]
        }
        '▐' => vec![Block::new(0.5, 0.0, 1.0, 1.0)],
        '░' | '▒' | '▓' => {
            let opacity = [0.25, 0.5, 0.75][(code - 0x2591) as usize];
            return Some(Blocks {
                rects: Vec::new(),
                shade: Some(opacity),
            });
        }
        '▔' => vec![Block::new(0.0, 0.0, 1.0, 0.125)],
        '▕' => vec![Block::new(0.875, 0.0, 1.0, 1.0)],
        '▖' => vec![LOWER_LEFT],
        '▗' => vec![LOWER_RIGHT],
        '▘' => vec![UPPER_LEFT],
        '▙' => vec![UPPER_LEFT, LOWER_LEFT, LOWER_RIGHT],
        '▚' => vec![UPPER_LEFT, LOWER_RIGHT],
        '▛' => vec![UPPER_LEFT, UPPER_RIGHT, LOWER_LEFT],
        '▜' => vec![UPPER_LEFT, UPPER_RIGHT, LOWER_RIGHT],
        '▝' => vec![UPPER_RIGHT],
        '▞' => vec![UPPER_RIGHT, LOWER_LEFT],
        '▟' => vec![UPPER_RIGHT, LOWER_LEFT, LOWER_RIGHT],
        _ => return None,
    };
    Some(Blocks { rects, shade: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_characters_are_left_to_the_font() {
        for character in ['a', ' ', '→', '日'] {
            assert_eq!(arms(character), None);
            assert_eq!(blocks(character), None);
            assert_eq!(double_line(character), None);
        }
    }

    #[test]
    fn lines_have_the_expected_arms() {
        use Weight::{Heavy, Light, None};
        let cross = arms('┼').unwrap();
        assert_eq!(
            (cross.up, cross.down, cross.left, cross.right),
            (Light, Light, Light, Light)
        );
        let top_left = arms('┌').unwrap();
        assert_eq!(
            (top_left.up, top_left.down, top_left.left, top_left.right),
            (None, Light, None, Light)
        );
        assert_eq!(arms('━').unwrap().left, Heavy);
        assert!(arms('╭').unwrap().rounded);
        assert!(!arms('┌').unwrap().rounded);
    }

    #[test]
    fn eighth_blocks_grow_from_the_expected_edge() {
        assert_eq!(blocks('▄').unwrap().rects, [Block::new(0.0, 0.5, 1.0, 1.0)]);
        assert_eq!(blocks('█').unwrap().rects, [Block::new(0.0, 0.0, 1.0, 1.0)]);
        assert_eq!(blocks('▁').unwrap().rects, [Block::new(0.0, 0.875, 1.0, 1.0)]);
        assert_eq!(blocks('▌').unwrap().rects, [Block::new(0.0, 0.0, 0.5, 1.0)]);
        assert_eq!(blocks('▏').unwrap().rects, [Block::new(0.0, 0.0, 0.125, 1.0)]);
        assert_eq!(blocks('▐').unwrap().rects, [Block::new(0.5, 0.0, 1.0, 1.0)]);
    }

    #[test]
    fn quadrants_and_shades() {
        assert_eq!(blocks('▛').unwrap().rects.len(), 3);
        assert_eq!(blocks('▚').unwrap().rects.len(), 2);
        assert_eq!(blocks('▒').unwrap().shade, Some(0.5));
    }
}
