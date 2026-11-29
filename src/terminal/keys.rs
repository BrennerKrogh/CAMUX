//! Translates key presses into the bytes a terminal program expects.

use alacritty_terminal::term::TermMode;
use eframe::egui::{Key, Modifiers};

/// The bytes to send for a key press, or `None` if the key sends nothing
/// itself. Printable characters arrive separately as text and are not handled
/// here.
pub fn key_bytes(key: Key, modifiers: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    // Cmd+Backspace deletes back to the start of the line (Ctrl+U), as in
    // macOS terminals.
    if (modifiers.command || modifiers.mac_cmd)
        && key == Key::Backspace
        && !modifiers.alt
        && !modifiers.ctrl
        && !modifiers.shift
    {
        return Some(vec![0x15]);
    }
    // Other Cmd combinations belong to the app, never to the program.
    if modifiers.command || modifiers.mac_cmd {
        return None;
    }

    if modifiers.ctrl
        && let Some(byte) = control_byte(key)
    {
        return Some(vec![byte]);
    }

    let alt_only = modifiers.alt && !modifiers.ctrl && !modifiers.shift;
    let bytes: Vec<u8> = match key {
        // Shift+Enter and Option+Enter insert a line break in tools such as
        // Claude Code instead of submitting.
        Key::Enter if modifiers.shift || modifiers.alt => b"\x1b\r".to_vec(),
        Key::Enter => b"\r".to_vec(),
        Key::Tab if modifiers.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Backspace if modifiers.alt => b"\x1b\x7f".to_vec(),
        Key::Backspace => b"\x7f".to_vec(),
        Key::Escape => b"\x1b".to_vec(),

        // Option+Left/Right move by word, as in macOS terminals.
        Key::ArrowLeft if alt_only => b"\x1bb".to_vec(),
        Key::ArrowRight if alt_only => b"\x1bf".to_vec(),
        Key::ArrowUp => cursor_key(b'A', modifiers, mode),
        Key::ArrowDown => cursor_key(b'B', modifiers, mode),
        Key::ArrowRight => cursor_key(b'C', modifiers, mode),
        Key::ArrowLeft => cursor_key(b'D', modifiers, mode),
        Key::Home => cursor_key(b'H', modifiers, mode),
        Key::End => cursor_key(b'F', modifiers, mode),

        Key::Insert => tilde_key(2, modifiers),
        Key::Delete => tilde_key(3, modifiers),
        Key::PageUp => tilde_key(5, modifiers),
        Key::PageDown => tilde_key(6, modifiers),

        Key::F1 => b"\x1bOP".to_vec(),
        Key::F2 => b"\x1bOQ".to_vec(),
        Key::F3 => b"\x1bOR".to_vec(),
        Key::F4 => b"\x1bOS".to_vec(),
        Key::F5 => tilde_key(15, modifiers),
        Key::F6 => tilde_key(17, modifiers),
        Key::F7 => tilde_key(18, modifiers),
        Key::F8 => tilde_key(19, modifiers),
        Key::F9 => tilde_key(20, modifiers),
        Key::F10 => tilde_key(21, modifiers),
        Key::F11 => tilde_key(23, modifiers),
        Key::F12 => tilde_key(24, modifiers),
        _ => return None,
    };
    Some(bytes)
}

/// Text pasted into the terminal. Programs that ask for it get the paste
/// wrapped in markers so they can tell it from typing.
pub fn paste_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // A paste must not be able to end the bracket itself.
        let text = text.replace('\x1b', "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        // Without bracketing, a line break is the Enter key.
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// A scroll-wheel step reported to a program that asked for mouse events.
/// `cell` is the column and row under the pointer, counted from zero.
pub fn wheel_bytes(up: bool, cell: (usize, usize), mode: TermMode) -> Vec<u8> {
    let button = if up { 64 } else { 65 };
    let (column, row) = (cell.0 + 1, cell.1 + 1);
    if mode.contains(TermMode::SGR_MOUSE) {
        format!("\x1b[<{button};{column};{row}M").into_bytes()
    } else {
        // The original encoding: one byte per value, offset by 32, which
        // cannot express positions past 223.
        let byte = |value: usize| (32 + value.min(223)) as u8;
        vec![0x1b, b'[', b'M', byte(button), byte(column), byte(row)]
    }
}

/// Ctrl+key as a control character.
fn control_byte(key: Key) -> Option<u8> {
    let letter = match key {
        Key::A => b'a',
        Key::B => b'b',
        Key::C => b'c',
        Key::D => b'd',
        Key::E => b'e',
        Key::F => b'f',
        Key::G => b'g',
        Key::H => b'h',
        Key::I => b'i',
        Key::J => b'j',
        Key::K => b'k',
        Key::L => b'l',
        Key::M => b'm',
        Key::N => b'n',
        Key::O => b'o',
        Key::P => b'p',
        Key::Q => b'q',
        Key::R => b'r',
        Key::S => b's',
        Key::T => b't',
        Key::U => b'u',
        Key::V => b'v',
        Key::W => b'w',
        Key::X => b'x',
        Key::Y => b'y',
        Key::Z => b'z',
        Key::Space => return Some(0x00),
        Key::OpenBracket => return Some(0x1b),
        Key::Backslash => return Some(0x1c),
        Key::CloseBracket => return Some(0x1d),
        Key::Slash => return Some(0x1f),
        _ => return None,
    };
    Some(letter & 0x1f)
}

/// The xterm modifier parameter: 1 plus Shift (1), Alt (2), Ctrl (4).
fn modifier_code(modifiers: Modifiers) -> Option<u8> {
    let code = u8::from(modifiers.shift) + 2 * u8::from(modifiers.alt) + 4 * u8::from(modifiers.ctrl);
    (code > 0).then_some(code + 1)
}

/// Arrow, Home and End keys.
fn cursor_key(letter: u8, modifiers: Modifiers, mode: TermMode) -> Vec<u8> {
    match modifier_code(modifiers) {
        Some(code) => format!("\x1b[1;{code}{}", letter as char).into_bytes(),
        None if mode.contains(TermMode::APP_CURSOR) => vec![0x1b, b'O', letter],
        None => vec![0x1b, b'[', letter],
    }
}

/// Keys encoded as a number followed by `~`.
fn tilde_key(number: u8, modifiers: Modifiers) -> Vec<u8> {
    match modifier_code(modifiers) {
        Some(code) => format!("\x1b[{number};{code}~").into_bytes(),
        None => format!("\x1b[{number}~").into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(key: Key) -> Option<Vec<u8>> {
        key_bytes(key, Modifiers::NONE, TermMode::NONE)
    }

    #[test]
    fn editing_keys() {
        assert_eq!(plain(Key::Enter), Some(b"\r".to_vec()));
        assert_eq!(plain(Key::Tab), Some(b"\t".to_vec()));
        assert_eq!(plain(Key::Backspace), Some(b"\x7f".to_vec()));
        assert_eq!(plain(Key::Escape), Some(b"\x1b".to_vec()));
        assert_eq!(plain(Key::Delete), Some(b"\x1b[3~".to_vec()));
        assert_eq!(
            key_bytes(Key::Tab, Modifiers::SHIFT, TermMode::NONE),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            key_bytes(Key::Enter, Modifiers::SHIFT, TermMode::NONE),
            Some(b"\x1b\r".to_vec())
        );
    }

    #[test]
    fn control_combinations() {
        let ctrl = |key| key_bytes(key, Modifiers::CTRL, TermMode::NONE);
        assert_eq!(ctrl(Key::C), Some(vec![0x03]));
        assert_eq!(ctrl(Key::D), Some(vec![0x04]));
        assert_eq!(ctrl(Key::L), Some(vec![0x0c]));
        assert_eq!(ctrl(Key::Z), Some(vec![0x1a]));
        assert_eq!(ctrl(Key::OpenBracket), Some(vec![0x1b]));
    }

    #[test]
    fn arrows_follow_the_cursor_key_mode() {
        assert_eq!(plain(Key::ArrowUp), Some(b"\x1b[A".to_vec()));
        assert_eq!(
            key_bytes(Key::ArrowUp, Modifiers::NONE, TermMode::APP_CURSOR),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            key_bytes(Key::ArrowRight, Modifiers::SHIFT, TermMode::NONE),
            Some(b"\x1b[1;2C".to_vec())
        );
        assert_eq!(
            key_bytes(Key::ArrowLeft, Modifiers::CTRL, TermMode::NONE),
            Some(b"\x1b[1;5D".to_vec())
        );
    }

    #[test]
    fn option_arrows_move_by_word() {
        assert_eq!(
            key_bytes(Key::ArrowLeft, Modifiers::ALT, TermMode::NONE),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            key_bytes(Key::ArrowRight, Modifiers::ALT, TermMode::NONE),
            Some(b"\x1bf".to_vec())
        );
    }

    #[test]
    fn command_combinations_are_left_to_the_app() {
        assert_eq!(key_bytes(Key::L, Modifiers::COMMAND, TermMode::NONE), None);
        assert_eq!(key_bytes(Key::Enter, Modifiers::COMMAND, TermMode::NONE), None);
    }

    #[test]
    fn letters_without_ctrl_send_nothing_here() {
        assert_eq!(plain(Key::A), None);
    }

    #[test]
    fn paste_is_bracketed_only_when_requested() {
        assert_eq!(paste_bytes("a\nb", TermMode::NONE), b"a\rb".to_vec());
        assert_eq!(
            paste_bytes("a\nb", TermMode::BRACKETED_PASTE),
            b"\x1b[200~a\nb\x1b[201~".to_vec()
        );
        // An escape inside the paste cannot close the bracket early.
        assert_eq!(
            paste_bytes("x\x1b[201~y", TermMode::BRACKETED_PASTE),
            b"\x1b[200~x[201~y\x1b[201~".to_vec()
        );
    }
}
