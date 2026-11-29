//! What the camux theme can change inside web pages, and the page camux
//! serves itself at `camux://start/`.

use egui::Color32;

/// The camux theme colors the browser uses, copied from the app's palette so
/// this crate does not depend on the app.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// Dark themes ask pages for their dark variant (`prefers-color-scheme`).
    pub dark: bool,
    pub plane: Color32,
    pub surface: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    pub grid: Color32,
    pub baseline: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    /// Single-hue themes (Night) tint every page towards this color.
    pub tint: Option<Color32>,
}

fn css_color(color: Color32) -> String {
    format!(
        "rgba({}, {}, {}, {:.3})",
        color.r(),
        color.g(),
        color.b(),
        f32::from(color.a()) / 255.0
    )
}

fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// The stylesheet added to every page: scroll bars, selection, form accents
/// and focus rings in theme colors. The site's own design is left alone,
/// except under a single-hue theme, where the whole page is tinted.
pub fn page_css(style: &Style) -> String {
    let mut css = format!(
        "::selection {{ background: {selection}; }}\n\
         :root {{ accent-color: {accent}; }}\n\
         :focus-visible {{ outline-color: {accent}; }}\n\
         ::-webkit-scrollbar {{ width: 11px; height: 11px; background: transparent; }}\n\
         ::-webkit-scrollbar-corner {{ background: transparent; }}\n\
         ::-webkit-scrollbar-thumb {{ background: {thumb}; border-radius: 6px; \
           border: 3px solid transparent; background-clip: content-box; }}\n\
         ::-webkit-scrollbar-thumb:hover {{ background: {thumb_hover}; \
           border: 3px solid transparent; background-clip: content-box; }}\n",
        selection = css_color(with_alpha(style.accent, 0x66)),
        accent = css_color(style.accent),
        thumb = css_color(style.baseline),
        thumb_hover = css_color(style.text_secondary),
    );
    if style.tint.is_some() {
        // Night: every color becomes a shade of red. Pages are asked for
        // their dark variant, so most are already dark before the tint.
        css.push_str(
            "html { filter: grayscale(1) sepia(1) saturate(5) hue-rotate(-45deg) \
             brightness(0.8) !important; }\n",
        );
    }
    css
}

/// Script that installs `css` as an extra stylesheet on the current page.
/// It uses a constructed stylesheet, which a site's Content Security Policy
/// does not block the way it blocks an inserted `<style>` element.
pub fn apply_script(css: &str) -> String {
    let css = serde_string(css);
    format!(
        "(function() {{\n\
           try {{\n\
             var css = {css};\n\
             var sheet = window.__camuxSheet;\n\
             if (!sheet) {{\n\
               sheet = new CSSStyleSheet();\n\
               window.__camuxSheet = sheet;\n\
             }}\n\
             sheet.replaceSync(css);\n\
             var attach = function() {{\n\
               if (document.adoptedStyleSheets.indexOf(sheet) < 0) {{\n\
                 document.adoptedStyleSheets = document.adoptedStyleSheets.concat([sheet]);\n\
               }}\n\
             }};\n\
             attach();\n\
             document.addEventListener('DOMContentLoaded', attach);\n\
           }} catch (e) {{}}\n\
         }})();"
    )
}

/// `text` as a JavaScript string literal.
fn serde_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '<' => out.push_str("\\u003c"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// The start page, drawn entirely in camux colors.
pub fn start_page(style: &Style) -> String {
    format!(
        r#"<!doctype html>
<html><head><meta charset="utf-8"><title>New page</title>
<style>
  html, body {{ margin: 0; height: 100%; background: {surface}; color: {text};
    font: 14px -apple-system, BlinkMacSystemFont, "Helvetica Neue", sans-serif; }}
  main {{ display: flex; flex-direction: column; align-items: center; justify-content: center;
    height: 100%; gap: 10px; text-align: center; padding: 0 24px; box-sizing: border-box; }}
  h1 {{ font-size: 18px; font-weight: 600; margin: 0; }}
  p {{ margin: 0; color: {secondary}; line-height: 1.5; }}
  kbd {{ font: 12px ui-monospace, Menlo, monospace; padding: 1px 5px; border-radius: 4px;
    border: 1px solid {baseline}; background: {grid}; color: {text}; }}
</style></head>
<body><main>
  <h1>camux browser</h1>
  <p>Type an address or a search in the bar above and press <kbd>Return</kbd>.</p>
  <p>Camux shortcuts keep working while a page has the keyboard.</p>
</main></body></html>"#,
        surface = css_color(style.surface),
        text = css_color(style.text),
        secondary = css_color(style.text_secondary),
        baseline = css_color(style.baseline),
        grid = css_color(style.grid),
    )
}

/// What the address bar's text should open: a URL as typed, a host with
/// `https://` added, or a web search.
pub fn resolve_address(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let has_scheme = input
        .split_once(':')
        .is_some_and(|(scheme, rest)| {
            !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
                && (rest.starts_with("//") || matches!(scheme, "about" | "data" | "mailto"))
        });
    if has_scheme {
        return Some(input.to_owned());
    }
    let looks_like_host = !input.contains(char::is_whitespace)
        && (input.contains('.') || input.starts_with("localhost"));
    if looks_like_host {
        let scheme = if input.starts_with("localhost") || input.starts_with("127.") {
            "http"
        } else {
            "https"
        };
        return Some(format!("{scheme}://{input}"));
    }
    Some(format!(
        "https://duckduckgo.com/?q={}",
        percent_encode(input)
    ))
}

fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
