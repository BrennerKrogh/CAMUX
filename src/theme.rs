//! Themes: the colors of surfaces, text, controls and chart marks.
//!
//! Each theme's chart colors were checked against that theme's `surface` for
//! contrast and colorblind separation. Changing a surface or a series color
//! needs re-checking; the series order is part of what was checked.

use eframe::egui::{self, Color32, Id, Stroke, Visuals};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    /// Neutral light theme.
    #[default]
    White,
    /// Pure black with white text and strong borders.
    HighContrast,
    /// Warm, orange-tinted light theme that is easier on the eyes than white.
    Solara,
    /// Dark blue.
    Obsidian,
    /// Red on black, for working at night without losing dark adaptation.
    Night,
}

impl Theme {
    /// The order themes are cycled in.
    pub const ALL: [Self; 5] = [
        Self::White,
        Self::HighContrast,
        Self::Solara,
        Self::Obsidian,
        Self::Night,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::White => "White",
            Self::HighContrast => "High contrast",
            Self::Solara => "Solara",
            Self::Obsidian => "Obsidian",
            Self::Night => "Night",
        }
    }

    /// Stable identifier used when the choice is saved.
    pub fn key(self) -> &'static str {
        match self {
            Self::White => "white",
            Self::HighContrast => "high-contrast",
            Self::Solara => "solara",
            Self::Obsidian => "obsidian",
            Self::Night => "night",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|theme| theme.key() == key)
    }

    /// The theme after this one, wrapping around.
    pub fn next(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|&theme| theme == self)
            .unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    pub fn palette(self) -> Palette {
        // Chart hues shared by the neutral themes, stepped per background.
        let series_on_light = [rgb(0x257de0), rgb(0xf47230), rgb(0x00b894), rgb(0xf2a600)];
        let series_on_dark = [rgb(0x338ced), rgb(0xe76624), rgb(0x00a888), rgb(0xd28e05)];
        let (good, warning, critical) = (rgb(0x0aac23), rgb(0xfbb315), rgb(0xdc3c3d));

        match self {
            Self::White => Palette {
                dark: false,
                plane: rgb(0xf9f9f9),
                surface: rgb(0xffffff),
                text: rgb(0x191919),
                text_secondary: rgb(0x666666),
                grid: rgb(0xe7e7e7),
                baseline: rgb(0xc2c2c2),
                accent: rgb(0x257de0),
                on_accent: rgb(0xffffff),
                series: series_on_light,
                good,
                warning,
                critical,
                ansi: ansi([
                    0x24292e, 0xcf222e, 0x116329, 0x7d4e00, 0x0550ae, 0x8250df, 0x1b7c83, 0x6e7781,
                    0x57606a, 0xa40e26, 0x1a7f37, 0x9a6700, 0x0969da, 0x8250df, 0x3192aa, 0x8c959f,
                ]),
                terminal_tint: None,
            },
            Self::HighContrast => Palette {
                dark: true,
                plane: rgb(0x000000),
                surface: rgb(0x000000),
                text: rgb(0xffffff),
                text_secondary: rgb(0xc8c8c8),
                grid: rgb(0x333333),
                baseline: rgb(0x8c8c8c),
                accent: rgb(0xffffff),
                on_accent: rgb(0x000000),
                series: series_on_dark,
                good,
                warning,
                critical,
                ansi: ansi([
                    0x000000, 0xff6b6b, 0x5af78e, 0xf3f99d, 0x6fb3ff, 0xff7ad9, 0x7cf3ff, 0xf2f2f2,
                    0x8c8c8c, 0xff8f8f, 0x8dffb0, 0xffffb8, 0x9ccaff, 0xff9fe5, 0xa8f8ff, 0xffffff,
                ]),
                terminal_tint: None,
            },
            Self::Solara => Palette {
                dark: false,
                plane: rgb(0xf4e4cc),
                surface: rgb(0xfbf3e6),
                text: rgb(0x3b2a1a),
                text_secondary: rgb(0x6f5a45),
                grid: rgb(0xecdcc4),
                baseline: rgb(0xcdb595),
                accent: rgb(0xc2571a),
                on_accent: rgb(0xffffff),
                // Deeper steps: the standard light hues wash out on cream.
                series: [rgb(0x1b64be), rgb(0xd9541a), rgb(0x008f73), rgb(0xb97f00)],
                good: rgb(0x23893a),
                warning: rgb(0xc98a00),
                critical: rgb(0xc9372c),
                ansi: ansi([
                    0x3b2a1a, 0xc9372c, 0x4f6f17, 0x8f6200, 0x1b64be, 0xa03f86, 0x00786a, 0x7a6652,
                    0x6f5a45, 0xa82a20, 0x476313, 0x7d5600, 0x154f99, 0x833070, 0x005f54, 0x8f7a63,
                ]),
                terminal_tint: None,
            },
            Self::Obsidian => Palette {
                dark: true,
                plane: rgb(0x0d1420),
                surface: rgb(0x131c2b),
                text: rgb(0xdbe4f0),
                text_secondary: rgb(0x8c9bb0),
                grid: rgb(0x24314a),
                baseline: rgb(0x3d4f70),
                accent: rgb(0x338ced),
                on_accent: rgb(0x0b1220),
                series: series_on_dark,
                good,
                warning,
                critical,
                ansi: ansi([
                    0x1b2436, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
                    0x6b7894, 0xff9aa8, 0xb9e08c, 0xf0c98a, 0x9dbbff, 0xd0b8ff, 0xa4e0ff, 0xe6ecff,
                ]),
                terminal_tint: None,
            },
            // Red only. Series and states cannot differ by hue here, so series
            // step from light to dark and states rely on their icon shape.
            Self::Night => Palette {
                dark: true,
                plane: rgb(0x000000),
                surface: rgb(0x000000),
                text: rgb(0xf0483a),
                text_secondary: rgb(0xc8372a),
                grid: rgb(0x2e0c09),
                baseline: rgb(0x5c1812),
                accent: rgb(0xb5342a),
                on_accent: rgb(0x000000),
                series: [rgb(0xff8072), rgb(0xe54b3c), rgb(0xb5342a), rgb(0x84231b)],
                good: rgb(0xb5342a),
                warning: rgb(0xe54b3c),
                critical: rgb(0xff8072),
                ansi: ansi([
                    0x000000, 0xff8072, 0xe54b3c, 0xf0483a, 0xb5342a, 0xc8372a, 0xd9463a, 0xf0483a,
                    0x84231b, 0xff8072, 0xe54b3c, 0xff8072, 0xc8372a, 0xe54b3c, 0xf0483a, 0xff8072,
                ]),
                terminal_tint: Some(rgb(0xff8072)),
            },
        }
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    /// Whether this is a dark theme; picks egui's base style.
    dark: bool,
    /// Window background.
    pub plane: Color32,
    /// Menu background; charts are drawn on this.
    pub surface: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    /// Empty track of a bar; resting fill of a control.
    pub grid: Color32,
    /// Chart baselines, separators and borders.
    pub baseline: Color32,
    /// Fill of a selected control or selected text.
    pub accent: Color32,
    /// Text on `accent`.
    pub on_accent: Color32,
    pub series: [Color32; 4],
    pub good: Color32,
    pub warning: Color32,
    pub critical: Color32,
    /// The 16 terminal colors a program can ask for by name: black, red,
    /// green, yellow, blue, magenta, cyan, white, then their bright variants.
    /// Chosen to be readable as text on `plane`.
    pub ansi: [Color32; 16],
    /// When set, every color a terminal program uses is reduced to a shade of
    /// this one, so the theme stays a single hue whatever the program asks for.
    pub terminal_tint: Option<Color32>,
}

impl Palette {
    /// Whether this is a dark theme.
    pub fn is_dark(&self) -> bool {
        self.dark
    }

    /// The palette of the theme last passed to [`apply`].
    pub fn for_ui(ui: &egui::Ui) -> Self {
        ui.ctx()
            .data(|data| data.get_temp(palette_id()))
            .unwrap_or_else(|| Theme::default().palette())
    }

    /// egui's own widgets (buttons, tooltips, separators, scroll bars) drawn
    /// in this palette.
    fn visuals(&self) -> Visuals {
        let mut visuals = if self.dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        visuals.panel_fill = self.plane;
        visuals.window_fill = self.surface;
        visuals.window_stroke = Stroke::new(1.0, self.baseline);
        visuals.extreme_bg_color = self.surface;
        visuals.faint_bg_color = self.grid;
        visuals.code_bg_color = self.grid;
        visuals.hyperlink_color = self.accent;
        visuals.warn_fg_color = self.warning;
        visuals.error_fg_color = self.critical;
        visuals.selection.bg_fill = self.accent;
        visuals.selection.stroke = Stroke::new(1.0, self.on_accent);

        let widgets = &mut visuals.widgets;
        widgets.noninteractive.bg_fill = self.surface;
        widgets.noninteractive.weak_bg_fill = self.surface;
        widgets.noninteractive.bg_stroke = Stroke::new(1.0, self.baseline);
        widgets.noninteractive.fg_stroke = Stroke::new(1.0, self.text);

        for state in [&mut widgets.inactive, &mut widgets.open] {
            state.bg_fill = self.grid;
            state.weak_bg_fill = self.grid;
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke = Stroke::new(1.0, self.text);
        }
        // Hover keeps the resting fill and adds an outline, so text contrast
        // is the same in both states.
        widgets.hovered.bg_fill = self.grid;
        widgets.hovered.weak_bg_fill = self.grid;
        widgets.hovered.bg_stroke = Stroke::new(1.0, self.text_secondary);
        widgets.hovered.fg_stroke = Stroke::new(1.5, self.text);

        widgets.active.bg_fill = self.accent;
        widgets.active.weak_bg_fill = self.accent;
        widgets.active.bg_stroke = Stroke::new(1.0, self.text);
        widgets.active.fg_stroke = Stroke::new(2.0, self.on_accent);

        visuals
    }
}

/// Makes `theme` the active theme for everything drawn in `ctx`.
pub fn apply(ctx: &egui::Context, theme: Theme) {
    let palette = theme.palette();
    let base = if palette.dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    // Fixing the base theme stops egui following the system appearance.
    ctx.set_theme(base);
    ctx.set_visuals_of(base, palette.visuals());
    ctx.data_mut(|data| data.insert_temp(palette_id(), palette));
}

/// Frame for a menu's content. Menus sit on the chart surface so marks keep
/// the contrast they were checked against.
#[cfg(test)]
pub fn menu_frame(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::new()
        .fill(Palette::for_ui(ui).surface)
        .inner_margin(8)
}

fn palette_id() -> Id {
    Id::unique("camux::theme::palette")
}

fn ansi(colors: [u32; 16]) -> [Color32; 16] {
    colors.map(rgb)
}

/// `0xRRGGBB` as an opaque color.
fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        for theme in Theme::ALL {
            assert_eq!(Theme::from_key(theme.key()), Some(theme));
        }
        assert_eq!(Theme::from_key("no-such-theme"), None);
    }

    #[test]
    fn next_visits_every_theme_then_wraps() {
        let mut theme = Theme::default();
        let mut seen = Vec::new();
        for _ in 0..Theme::ALL.len() {
            seen.push(theme);
            theme = theme.next();
        }
        assert_eq!(seen, Theme::ALL);
        assert_eq!(theme, Theme::default());
    }

    #[test]
    fn apply_changes_the_palette_in_use() {
        let ctx = egui::Context::default();
        apply(&ctx, Theme::Night);
        let stored: Option<Palette> = ctx.data(|data| data.get_temp(palette_id()));
        let stored = stored.expect("palette is stored");
        assert_eq!(stored.text, Theme::Night.palette().text);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
    }
}
