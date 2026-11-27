//! Adds system fonts behind the bundled fonts, so symbols that terminal
//! programs print (spinners, check marks, arrows) have glyphs.

use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

/// Name, file, and index within the file. Tried in this order after the
/// bundled font; these are the fonts macOS itself falls back to for the
/// symbols Claude Code and Codex use.
const FALLBACKS: [(&str, &str, u32); 4] = [
    ("Menlo", "/System/Library/Fonts/Menlo.ttc", 0),
    ("Apple Symbols", "/System/Library/Fonts/Apple Symbols.ttf", 0),
    ("Apple Braille", "/System/Library/Fonts/Apple Braille.ttf", 0),
    (
        "STIX Two Math",
        "/System/Library/Fonts/Supplemental/STIXTwoMath.otf",
        0,
    ),
];

/// Fonts that cannot be read are skipped.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    for (name, path, index) in FALLBACKS {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let mut data = FontData::from_owned(bytes);
        data.index = index;
        fonts.font_data.insert(name.to_owned(), Arc::new(data));
        // Proportional text shows what users type to agents, which can hold
        // the same symbols.
        for family in [FontFamily::Monospace, FontFamily::Proportional] {
            fonts.families.entry(family).or_default().push(name.to_owned());
        }
    }
    ctx.set_fonts(fonts);
}
