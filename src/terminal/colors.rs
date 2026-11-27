//! Resolves the colors a terminal program asks for against the active theme.

use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use eframe::egui::Color32;

use crate::theme::Palette;

/// How one cell is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellColors {
    pub foreground: Color32,
    /// `None` leaves the terminal background showing.
    pub background: Option<Color32>,
}

/// The colors of `cell`. `overrides` holds colors the program redefined at
/// run time.
pub fn cell_colors(cell: &Cell, overrides: &Colors, palette: &Palette) -> CellColors {
    let mut foreground = resolve(cell.fg, overrides, palette);
    let mut background = resolve(cell.bg, overrides, palette);
    let mut has_background = !matches!(cell.bg, Color::Named(NamedColor::Background));

    if cell.flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut foreground, &mut background);
        has_background = true;
    }
    // Theme colors already suit the theme; only colors the program chose
    // itself are tinted.
    if let Some(tint) = palette.terminal_tint {
        if !foreground.themed {
            foreground.color = tint_foreground(foreground.color, tint);
        }
        if !background.themed {
            background.color = tint_background(background.color, tint);
        }
    }
    let (mut foreground, background) = (foreground.color, background.color);
    // With one hue, text and its background can end up equally bright.
    if palette.terminal_tint.is_some()
        && has_background
        && (brightness(foreground) - brightness(background)).abs() < 0.2
    {
        foreground = if brightness(background) > 0.15 {
            palette.plane
        } else {
            palette.text
        };
    }
    if cell.flags.contains(Flags::DIM) {
        foreground = mix(foreground, background, 0.4);
    }
    if cell.flags.contains(Flags::HIDDEN) {
        foreground = background;
    }

    CellColors {
        foreground,
        background: has_background.then_some(background),
    }
}

/// A terminal color before any tint.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Resolved {
    color: Color32,
    /// Whether the color was supplied by the theme rather than the program.
    themed: bool,
}

fn resolve(color: Color, overrides: &Colors, palette: &Palette) -> Resolved {
    let custom = |rgb: Rgb| Resolved {
        color: from_rgb(rgb),
        themed: false,
    };
    match color {
        Color::Spec(rgb) => custom(rgb),
        Color::Indexed(index) => overrides[usize::from(index)]
            .map(custom)
            .unwrap_or(Resolved {
                color: indexed(index, palette),
                themed: index < 16,
            }),
        Color::Named(name) => overrides[name].map(custom).unwrap_or(Resolved {
            color: named(name, palette),
            themed: true,
        }),
    }
}

/// The color at `index` of the terminal's color table, for programs that ask
/// what a color currently is.
pub fn by_index(index: usize, overrides: &Colors, palette: &Palette) -> Rgb {
    let color = overrides[index].map(from_rgb).unwrap_or_else(|| {
        if let Ok(index) = u8::try_from(index) {
            indexed(index, palette)
        } else if index == NamedColor::Background as usize {
            palette.plane
        } else {
            palette.text
        }
    });
    Rgb {
        r: color.r(),
        g: color.g(),
        b: color.b(),
    }
}

fn named(name: NamedColor, palette: &Palette) -> Color32 {
    let index = name as usize;
    match name {
        _ if index < 16 => palette.ansi[index],
        NamedColor::Background => palette.plane,
        NamedColor::DimForeground => palette.text_secondary,
        NamedColor::DimBlack => dim(palette.ansi[0], palette),
        NamedColor::DimRed => dim(palette.ansi[1], palette),
        NamedColor::DimGreen => dim(palette.ansi[2], palette),
        NamedColor::DimYellow => dim(palette.ansi[3], palette),
        NamedColor::DimBlue => dim(palette.ansi[4], palette),
        NamedColor::DimMagenta => dim(palette.ansi[5], palette),
        NamedColor::DimCyan => dim(palette.ansi[6], palette),
        NamedColor::DimWhite => dim(palette.ansi[7], palette),
        // Foreground, bright foreground and cursor.
        _ => palette.text,
    }
}

/// The 256-color table: 16 theme colors, a 6x6x6 color cube, then 24 grays.
fn indexed(index: u8, palette: &Palette) -> Color32 {
    match index {
        0..=15 => palette.ansi[usize::from(index)],
        16..=231 => {
            let index = index - 16;
            let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
            Color32::from_rgb(level(index / 36), level(index / 6 % 6), level(index % 6))
        }
        232..=255 => {
            let gray = 8 + 10 * (index - 232);
            Color32::from_rgb(gray, gray, gray)
        }
    }
}

fn dim(color: Color32, palette: &Palette) -> Color32 {
    mix(color, palette.plane, 0.4)
}

fn from_rgb(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

/// `amount` of `b` blended into `a`.
fn mix(a: Color32, b: Color32, amount: f32) -> Color32 {
    let channel = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * amount) as u8;
    Color32::from_rgb(
        channel(a.r(), b.r()),
        channel(a.g(), b.g()),
        channel(a.b(), b.b()),
    )
}

/// Perceived brightness, 0.0..=1.0.
fn brightness(color: Color32) -> f32 {
    (0.2126 * f32::from(color.r()) + 0.7152 * f32::from(color.g()) + 0.0722 * f32::from(color.b()))
        / 255.0
}

fn scaled(tint: Color32, factor: f32) -> Color32 {
    let channel = |value: u8| (f32::from(value) * factor) as u8;
    Color32::from_rgb(channel(tint.r()), channel(tint.g()), channel(tint.b()))
}

/// Text keeps a floor of brightness so dark colors stay readable.
fn tint_foreground(color: Color32, tint: Color32) -> Color32 {
    scaled(tint, 0.4 + 0.6 * brightness(color))
}

/// Backgrounds are held well below text so text on them stays readable.
fn tint_background(color: Color32, tint: Color32) -> Color32 {
    scaled(tint, 0.45 * brightness(color))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn cell(fg: Color, bg: Color, flags: Flags) -> Cell {
        Cell {
            fg,
            bg,
            flags,
            ..Cell::default()
        }
    }

    #[test]
    fn default_cell_uses_theme_text_on_no_background() {
        let palette = Theme::Obsidian.palette();
        let colors = cell_colors(&Cell::default(), &Colors::default(), &palette);
        assert_eq!(colors.foreground, palette.text);
        assert_eq!(colors.background, None);
    }

    #[test]
    fn named_and_indexed_colors_come_from_the_theme() {
        let palette = Theme::White.palette();
        let overrides = Colors::default();
        assert_eq!(
            resolve(Color::Named(NamedColor::Red), &overrides, &palette).color,
            palette.ansi[1]
        );
        assert_eq!(
            resolve(Color::Indexed(12), &overrides, &palette).color,
            palette.ansi[12]
        );
    }

    #[test]
    fn color_cube_and_grays_follow_the_xterm_table() {
        let palette = Theme::White.palette();
        assert_eq!(indexed(16, &palette), Color32::from_rgb(0, 0, 0));
        assert_eq!(indexed(196, &palette), Color32::from_rgb(255, 0, 0));
        assert_eq!(indexed(231, &palette), Color32::from_rgb(255, 255, 255));
        assert_eq!(indexed(232, &palette), Color32::from_rgb(8, 8, 8));
        assert_eq!(indexed(255, &palette), Color32::from_rgb(238, 238, 238));
    }

    #[test]
    fn inverse_swaps_and_fills_the_background() {
        let palette = Theme::White.palette();
        let colors = cell_colors(
            &cell(
                Color::Named(NamedColor::Foreground),
                Color::Named(NamedColor::Background),
                Flags::INVERSE,
            ),
            &Colors::default(),
            &palette,
        );
        assert_eq!(colors.foreground, palette.plane);
        assert_eq!(colors.background, Some(palette.text));
    }

    #[test]
    fn night_theme_leaves_its_own_colors_alone() {
        let palette = Theme::Night.palette();
        let colors = cell_colors(&Cell::default(), &Colors::default(), &palette);
        assert_eq!(colors.foreground, palette.text);

        let named_red = cell(
            Color::Named(NamedColor::Red),
            Color::Named(NamedColor::Background),
            Flags::empty(),
        );
        let colors = cell_colors(&named_red, &Colors::default(), &palette);
        assert_eq!(colors.foreground, palette.ansi[1]);
    }

    #[test]
    fn night_theme_keeps_text_readable_on_colored_backgrounds() {
        let palette = Theme::Night.palette();
        // Default text on a named background: both would be bright red.
        let on_green = cell(
            Color::Named(NamedColor::Foreground),
            Color::Named(NamedColor::Green),
            Flags::empty(),
        );
        let colors = cell_colors(&on_green, &Colors::default(), &palette);
        let background = colors.background.expect("explicit background");
        assert!(
            (brightness(colors.foreground) - brightness(background)).abs() >= 0.2,
            "{colors:?}"
        );
    }

    #[test]
    fn night_theme_reduces_every_color_to_red() {
        let palette = Theme::Night.palette();
        let blue_on_green = cell(
            Color::Spec(Rgb { r: 40, g: 90, b: 255 }),
            Color::Spec(Rgb { r: 0, g: 200, b: 0 }),
            Flags::empty(),
        );
        let colors = cell_colors(&blue_on_green, &Colors::default(), &palette);
        for color in [colors.foreground, colors.background.expect("explicit background")] {
            assert!(color.r() > color.g() && color.r() > color.b(), "{color:?}");
            assert!(color.b() < 80, "{color:?}");
        }
    }
}
