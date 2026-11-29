//! The camux browser menu.
//!
//! Pages render in WKWebViews (Safari's engine, through wry), one per tab,
//! placed as native views over the space the menu reserves. Everything
//! around the page (tabs, address bar, buttons, messages) is drawn with egui
//! in camux colors.
//!
//! Keyboard: while the browser is selected (a page or the address field has
//! the keyboard), browser shortcuts come before camux's own:
//! Cmd+R reload, Cmd+T new tab, Cmd+W close tab, Cmd+L address field,
//! Cmd+[ / Cmd+] back and forward, Cmd+Shift+[ / ] previous and next tab,
//! Cmd+1..8 a tab, Cmd+9 the last tab, Cmd+Plus / Cmd+Minus / Cmd+0 page
//! zoom (remembered per site), and Cmd+C/X/V/A/Z/Shift+Z editing.
//!
//! Isolation:
//! - Web content runs in WebKit's own processes. A page that crashes takes
//!   down only its WebContent process; camux is told and reloads the page.
//! - A panic in this crate's Rust code is caught; the browser shuts its pages
//!   and offers to start again, and the rest of camux carries on.
//! - Each tab's back/forward list, scroll position and form contents are
//!   saved under the state directory and restored when camux starts again.
//!   Cookies and logins live in WebKit's persistent store.

mod mac;
mod style;

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::text::{CCursor, CCursorRange};
use egui::{Align, Key, KeyboardShortcut, Layout, Modifiers, RichText, Sense, Ui, vec2};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::raw_window_handle::HasWindowHandle;
use wry::{NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtDarwin};

pub use style::Style;

const START_URL: &str = "camux://start/";
const SESSION_FILE: &str = "tabs.bin";
/// The single-tab session written by earlier versions.
const OLD_SESSION_FILE: &str = "session.bin";
const SESSION_MAGIC: &[u8; 4] = b"CMXT";
/// Page zoom chosen per site, one `host<TAB>factor` per line.
const ZOOM_FILE: &str = "zoom.tsv";
/// The zoom steps Cmd+Plus and Cmd+Minus move between, as in Safari.
const ZOOM_STEPS: [f64; 13] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0,
];
/// Two crashes this close together stop the automatic reload.
const CRASH_LOOP: Duration = Duration::from_secs(30);
/// Least time between two session saves while browsing.
const SAVE_EVERY: Duration = Duration::from_secs(3);
const TAB_WIDTH: f32 = 170.0;
const MIN_TAB_WIDTH: f32 = 70.0;
const TAB_HEIGHT: f32 = 24.0;

/// A browser shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Reload,
    NewTab,
    CloseTab,
    FocusAddress,
    Back,
    Forward,
    NextTab,
    PreviousTab,
    /// By position; 8 means the last tab, as Cmd+9 does in browsers.
    SelectTab(usize),
    ZoomIn,
    ZoomOut,
    ZoomReset,
}

impl Command {
    fn shortcut_label(self) -> &'static str {
        match self {
            Self::PreviousTab => "Previous browser tab",
            Self::NextTab => "Next browser tab",
            Self::Reload => "Reload the page",
            Self::NewTab => "New browser tab",
            Self::CloseTab => "Close the browser tab",
            Self::FocusAddress => "Focus the address bar",
            Self::Back => "Back",
            Self::Forward => "Forward",
            Self::SelectTab(_) => "Select a browser tab",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::ZoomReset => "Reset page zoom",
        }
    }

    /// The command for Command plus `key`, without Shift.
    fn for_key(key: char) -> Option<Self> {
        Some(match key {
            'r' => Self::Reload,
            't' => Self::NewTab,
            'w' => Self::CloseTab,
            'l' => Self::FocusAddress,
            '[' => Self::Back,
            ']' => Self::Forward,
            '1'..='9' => Self::SelectTab(key as usize - '1' as usize),
            '=' | '+' => Self::ZoomIn,
            '-' => Self::ZoomOut,
            '0' => Self::ZoomReset,
            _ => return None,
        })
    }

    /// The same shortcuts as egui sees them, for when the address field has
    /// the keyboard.
    fn shortcuts() -> Vec<(KeyboardShortcut, Self)> {
        let command = Modifiers::COMMAND;
        let shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let mut list = vec![
            (
                KeyboardShortcut::new(shift, Key::OpenBracket),
                Self::PreviousTab,
            ),
            (
                KeyboardShortcut::new(shift, Key::CloseBracket),
                Self::NextTab,
            ),
            (KeyboardShortcut::new(command, Key::R), Self::Reload),
            (KeyboardShortcut::new(command, Key::T), Self::NewTab),
            (KeyboardShortcut::new(command, Key::W), Self::CloseTab),
            (KeyboardShortcut::new(command, Key::L), Self::FocusAddress),
            (KeyboardShortcut::new(command, Key::OpenBracket), Self::Back),
            (
                KeyboardShortcut::new(command, Key::CloseBracket),
                Self::Forward,
            ),
            (KeyboardShortcut::new(command, Key::Plus), Self::ZoomIn),
            (KeyboardShortcut::new(command, Key::Equals), Self::ZoomIn),
            (KeyboardShortcut::new(command, Key::Minus), Self::ZoomOut),
            (KeyboardShortcut::new(command, Key::Num0), Self::ZoomReset),
        ];
        let digits = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        for (index, key) in digits.into_iter().enumerate() {
            list.push((KeyboardShortcut::new(command, key), Self::SelectTab(index)));
        }
        list
    }
}

/// What wry's callbacks report for one tab, read by the next frame.
#[derive(Default)]
struct Shared {
    url: String,
    title: String,
    loading: bool,
    /// The page's WebContent process ended.
    crashed: bool,
    /// The theme stylesheet needs (re)applying to the current page.
    restyle: bool,
    /// An address to load in this tab.
    open: Option<String>,
    /// Something worth saving changed.
    changed: bool,
}

struct Tab {
    shared: Rc<RefCell<Shared>>,
    /// Created when the tab is first shown.
    webview: Option<WebView>,
    /// Saved state to restore when the web view is created.
    restore: Option<Vec<u8>>,
    /// Address to load when the web view is created.
    first_url: Option<String>,
    /// The style generation last applied to this tab's web view.
    style_generation: u64,
    /// Why the page is not showing: it crashed repeatedly, or WebKit could
    /// not create it.
    crash_note: Option<String>,
    last_crash: Option<Instant>,
    /// The site and zoom last applied to the web view.
    applied_zoom: Option<(String, f64)>,
}

impl Tab {
    fn new(first_url: Option<String>, restore: Option<Vec<u8>>) -> Self {
        Self {
            shared: Rc::default(),
            webview: None,
            restore,
            first_url,
            style_generation: 0,
            crash_note: None,
            last_crash: None,
            applied_zoom: None,
        }
    }

    fn host(&self) -> String {
        host_of(&self.shared.borrow().url)
    }

    fn label(&self) -> String {
        let shared = self.shared.borrow();
        if !shared.title.trim().is_empty() {
            return shared.title.trim().to_owned();
        }
        let url = &shared.url;
        if url.is_empty() || url == START_URL {
            return "New tab".to_owned();
        }
        url.split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or(url)
            .to_owned()
    }

    /// The tab's state for the session file.
    fn session_state(&self) -> Vec<u8> {
        self.webview
            .as_ref()
            .and_then(mac::interaction_state)
            .or_else(|| self.restore.clone())
            .unwrap_or_default()
    }
}

pub struct Browser {
    state_dir: Option<PathBuf>,
    /// The start page, read by WebKit's URL loading, which may be off the
    /// main thread.
    start_html: Arc<Mutex<String>>,
    css: String,
    style: Option<Style>,
    style_generation: u64,
    tabs: Vec<Tab>,
    active: usize,
    /// Links that asked for a new window; each opens in a new tab.
    new_tabs: Rc<RefCell<Vec<String>>>,
    monitor: Option<mac::KeyMonitor>,
    /// Camux shortcut letters to catch while a page has the keyboard.
    intercept: Vec<char>,
    caught: Rc<RefCell<Vec<char>>>,
    commands: Rc<RefCell<Vec<Command>>>,
    /// Where the page goes this frame, in points. `None` hides it.
    page: Option<egui::Rect>,
    address: String,
    address_id: Option<egui::Id>,
    editing_address: bool,
    focus_address: bool,
    /// Give the active page the keyboard once it is showing.
    focus_page: bool,
    /// Why the browser stopped, when its own code failed.
    failure: Option<String>,
    last_save: Option<Instant>,
    /// Page zoom by site; sites at 100% are left out.
    zooms: HashMap<String, f64>,
}

impl Browser {
    pub fn shortcut_help(ctx: &egui::Context) -> Vec<(&'static str, String)> {
        Command::shortcuts()
            .into_iter()
            .filter_map(|(shortcut, command)| {
                let keys = match command {
                    Command::SelectTab(0) => format!("{}–9", ctx.format_shortcut(&shortcut)),
                    Command::SelectTab(_) => return None,
                    Command::ZoomIn if shortcut.logical_key == Key::Equals => return None,
                    Command::ZoomIn => format!(
                        "{} / {}",
                        ctx.format_shortcut(&shortcut),
                        ctx.format_shortcut(&KeyboardShortcut::new(
                            Modifiers::COMMAND,
                            Key::Equals
                        ))
                    ),
                    _ => ctx.format_shortcut(&shortcut),
                };
                Some((command.shortcut_label(), keys))
            })
            .collect()
    }

    /// Keep the native web view from covering an egui overlay.
    pub fn obscure(&mut self, overlay: egui::Rect) {
        if self.page.is_some_and(|page| page.intersects(overlay)) {
            self.page = None;
        }
    }

    /// `state_dir` keeps the session between runs; `None` keeps nothing.
    /// `intercept` lists the letters of camux's Command shortcuts, which stay
    /// with camux while a page has the keyboard (unless the browser uses the
    /// same letter).
    pub fn new(state_dir: Option<PathBuf>, intercept: Vec<char>) -> Self {
        let mut browser = Self {
            state_dir,
            start_html: Arc::default(),
            css: String::new(),
            style: None,
            style_generation: 0,
            tabs: Vec::new(),
            active: 0,
            new_tabs: Rc::default(),
            monitor: None,
            intercept,
            caught: Rc::default(),
            commands: Rc::default(),
            page: None,
            address: String::new(),
            address_id: None,
            editing_address: false,
            focus_address: false,
            focus_page: false,
            failure: None,
            last_save: None,
            zooms: HashMap::new(),
        };
        browser.load_session();
        browser.load_zooms();
        browser
    }

    /// Camux shortcut letters pressed while a page had the keyboard, oldest
    /// first.
    pub fn take_caught_keys(&mut self) -> Vec<char> {
        self.caught
            .try_borrow_mut()
            .map(|mut caught| std::mem::take(&mut *caught))
            .unwrap_or_default()
    }

    /// Gives the browser the keyboard, for when it has just been brought on
    /// screen: the page, or the address field if the tab has no page yet.
    pub fn focus(&mut self) {
        let blank = self.active_tab().is_none_or(|tab| {
            let url = &tab.shared.borrow().url;
            (url.is_empty() || url == START_URL) && tab.first_url.is_none() && tab.restore.is_none()
        });
        self.editing_address = false;
        self.focus_address = blank;
        self.focus_page = !blank;
    }

    /// Whether a page has the keyboard. Key presses then go to the page and
    /// egui does not see them.
    pub fn has_keyboard(&self) -> bool {
        self.failure.is_none() && self.page_has_keyboard()
    }

    /// Takes the keyboard away from the browser, for when it leaves the
    /// screen.
    pub fn blur(&mut self) {
        self.release_keyboard();
        self.focus_address = false;
        self.focus_page = false;
    }

    /// Handles browser shortcuts before camux sees them. Call at the start of
    /// the frame, before camux checks its own shortcuts. Presses made while a
    /// page had the keyboard arrive here too.
    pub fn consume_shortcuts(&mut self, ctx: &egui::Context) {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut commands = self
                .commands
                .try_borrow_mut()
                .map(|mut commands| std::mem::take(&mut *commands))
                .unwrap_or_default();
            let address_focused = self
                .address_id
                .is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)));
            if address_focused {
                ctx.input_mut(|input| {
                    for (shortcut, command) in Command::shortcuts() {
                        if input.consume_shortcut(&shortcut) {
                            commands.push(command);
                        }
                    }
                });
            }
            for command in commands {
                self.run(command, ctx);
            }
        }));
        if let Err(panic) = result {
            self.fail(panic);
        }
    }

    /// Draws the tabs and address bar and reserves the rest of `ui` for the
    /// page. The page itself moves there in [`Self::sync`].
    pub fn ui(&mut self, ui: &mut Ui, style: &Style) {
        let result = catch_unwind(AssertUnwindSafe(|| self.ui_inner(ui, style)));
        if let Err(panic) = result {
            self.fail(panic);
        }
    }

    /// Creates, moves, shows or hides pages to match what [`Self::ui`] laid
    /// out this frame. Call once per frame, after the menus are drawn.
    pub fn sync(&mut self, ctx: &egui::Context, window: &impl HasWindowHandle) {
        let result = catch_unwind(AssertUnwindSafe(|| self.sync_inner(ctx, window)));
        if let Err(panic) = result {
            self.fail(panic);
        }
        self.page = None;
    }

    /// Saves the session now. Call when camux quits.
    pub fn save(&mut self) {
        let _ = catch_unwind(AssertUnwindSafe(|| self.save_session()));
    }

    fn fail(&mut self, panic: Box<dyn std::any::Any + Send>) {
        let message = panic
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown error".to_owned());
        self.save();
        self.monitor = None;
        self.tabs.clear();
        self.failure = Some(message);
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn active_view(&self) -> Option<&WebView> {
        self.active_tab().and_then(|tab| tab.webview.as_ref())
    }

    fn page_has_keyboard(&self) -> bool {
        self.tabs
            .iter()
            .filter_map(|tab| tab.webview.as_ref())
            .any(mac::has_keyboard)
    }

    /// Takes the keyboard back from the page so egui (the address field)
    /// gets key presses again.
    fn release_keyboard(&self) {
        for view in self.tabs.iter().filter_map(|tab| tab.webview.as_ref()) {
            if mac::has_keyboard(view) {
                let _ = view.focus_parent();
            }
        }
    }

    fn select(&mut self, index: usize) {
        if index >= self.tabs.len() || index == self.active {
            return;
        }
        if self.page_has_keyboard() {
            self.release_keyboard();
            self.focus_page = true;
        }
        self.active = index;
        self.editing_address = false;
    }

    fn open_tab(&mut self, url: Option<String>) {
        self.release_keyboard();
        let new_page = url.is_none();
        self.tabs.push(Tab::new(url, None));
        self.active = self.tabs.len() - 1;
        self.editing_address = false;
        self.focus_address = new_page;
        self.focus_page = !new_page;
    }

    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let had_keyboard = self.tabs[index]
            .webview
            .as_ref()
            .is_some_and(mac::has_keyboard);
        if had_keyboard {
            self.release_keyboard();
        }
        // Dropping the web view takes it out of the window.
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.tabs.push(Tab::new(None, None));
            self.focus_address = true;
        } else if had_keyboard {
            self.focus_page = true;
        }
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1).min(self.tabs.len() - 1);
        }
        self.editing_address = false;
        self.save_session();
    }

    fn run(&mut self, command: Command, ctx: &egui::Context) {
        if self.failure.is_some() {
            return;
        }
        match command {
            Command::Reload => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.crash_note = None;
                    tab.last_crash = None;
                    if let Some(view) = &tab.webview {
                        let _ = view.reload();
                    }
                }
            }
            Command::NewTab => self.open_tab(None),
            Command::CloseTab => self.close_tab(self.active),
            Command::FocusAddress => {
                self.release_keyboard();
                self.focus_address = true;
            }
            Command::Back => {
                if let Some(view) = self.active_view() {
                    let _ = view.go_back();
                }
            }
            Command::Forward => {
                if let Some(view) = self.active_view() {
                    let _ = view.go_forward();
                }
            }
            Command::NextTab => {
                if !self.tabs.is_empty() {
                    self.select((self.active + 1) % self.tabs.len());
                }
            }
            Command::PreviousTab => {
                if !self.tabs.is_empty() {
                    self.select((self.active + self.tabs.len() - 1) % self.tabs.len());
                }
            }
            Command::ZoomIn | Command::ZoomOut | Command::ZoomReset => {
                let Some(host) = self.active_tab().map(Tab::host) else {
                    return;
                };
                let current = self.zoom_for(&host);
                let next = match command {
                    Command::ZoomIn => ZOOM_STEPS
                        .into_iter()
                        .find(|step| *step > current + 0.001)
                        .unwrap_or(current),
                    Command::ZoomOut => ZOOM_STEPS
                        .into_iter()
                        .rev()
                        .find(|step| *step < current - 0.001)
                        .unwrap_or(current),
                    _ => 1.0,
                };
                if (next - 1.0).abs() < 0.001 {
                    self.zooms.remove(&host);
                } else {
                    self.zooms.insert(host, next);
                }
                self.save_zooms();
            }
            Command::SelectTab(index) => {
                let index = if index >= 8 {
                    self.tabs.len().saturating_sub(1)
                } else {
                    index
                };
                self.select(index);
            }
        }
        ctx.request_repaint();
    }

    fn ui_inner(&mut self, ui: &mut Ui, style: &Style) {
        if self.style.as_ref() != Some(style) {
            self.css = style::page_css(style);
            if let Ok(mut html) = self.start_html.lock() {
                *html = style::start_page(style);
            }
            self.style = Some(style.clone());
            self.style_generation += 1;
        }

        if let Some(failure) = self.failure.clone() {
            ui.add_space(8.0);
            ui.label(RichText::new("The browser stopped.").color(style.text));
            ui.label(RichText::new(failure).color(style.text_secondary));
            ui.add_space(6.0);
            if ui.button("Start again").clicked() {
                self.failure = None;
                self.load_session();
            }
            return;
        }
        if self.tabs.is_empty() {
            self.tabs.push(Tab::new(None, None));
            self.active = 0;
        }

        ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
        if self.tabs.len() > 1 {
            self.tab_strip(ui, style);
            ui.add_space(6.0);
        }
        self.address_bar(ui, style);

        let note = self.active_tab().and_then(|tab| tab.crash_note.clone());
        if let Some(note) = &note {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(note).color(style.text_secondary));
                if ui.button("Try again").clicked()
                    && let Some(tab) = self.tabs.get_mut(self.active)
                {
                    tab.crash_note = None;
                    tab.last_crash = None;
                    if let Some(view) = &tab.webview {
                        let _ = view.reload();
                    }
                }
            });
        }

        ui.add_space(6.0);
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0, style.baseline);

        let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        ui.painter().rect_filled(rect, 0, style.surface);
        let visible = rect.intersect(ui.clip_rect());
        if note.is_none() && visible.width() >= 1.0 && visible.height() >= 1.0 {
            self.page = Some(visible);
        }
    }

    fn tab_strip(&mut self, ui: &mut Ui, style: &Style) {
        let mut select = None;
        let mut close = None;
        let mut new_tab = false;
        let count = self.tabs.len() as f32;
        // Tabs shrink to fit, down to a width that still shows a few letters.
        let width = ((ui.available_width() - 30.0) / count - 2.0).clamp(MIN_TAB_WIDTH, TAB_WIDTH);
        egui::ScrollArea::horizontal()
            .id_salt("browser-tabs")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                    for (index, tab) in self.tabs.iter().enumerate() {
                        let active = index == self.active;
                        let label = tab.label();
                        let loading = tab.shared.borrow().loading;
                        let (rect, body) =
                            ui.allocate_exact_size(vec2(width, TAB_HEIGHT), Sense::click());
                        let close_rect = egui::Rect::from_center_size(
                            egui::pos2(rect.right() - 11.0, rect.center().y),
                            vec2(16.0, 16.0),
                        );
                        let close_button = ui.interact(
                            close_rect,
                            ui.scope_id().with(("browser-tab-close", index)),
                            Sense::click(),
                        );
                        let hovered = body.hovered() || close_button.hovered();

                        let painter = ui.painter();
                        let fill = if active || hovered {
                            style.grid
                        } else {
                            style.surface
                        };
                        let stroke = if active { style.baseline } else { fill };
                        painter.rect(
                            rect,
                            5,
                            fill,
                            egui::Stroke::new(1.0, stroke),
                            egui::StrokeKind::Inside,
                        );
                        let mut left = rect.left() + 8.0;
                        if loading {
                            let spinner = egui::Rect::from_center_size(
                                egui::pos2(left + 5.0, rect.center().y),
                                vec2(10.0, 10.0),
                            );
                            egui::Spinner::new()
                                .color(style.accent)
                                .paint_at(ui, spinner);
                            left += 15.0;
                        }
                        let text_color = if active {
                            style.text
                        } else {
                            style.text_secondary
                        };
                        let galley =
                            egui::WidgetText::from(RichText::new(&label).color(text_color))
                                .into_galley(
                                    ui,
                                    Some(egui::TextWrapMode::Truncate),
                                    (close_rect.left() - 4.0 - left).max(0.0),
                                    egui::TextStyle::Body,
                                );
                        let text_pos = egui::pos2(left, rect.center().y - galley.size().y / 2.0);
                        ui.painter().galley(text_pos, galley, text_color);
                        if active || hovered {
                            let color = if close_button.hovered() {
                                style.text
                            } else {
                                style.text_secondary
                            };
                            ui.painter().text(
                                close_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "×",
                                egui::FontId::proportional(14.0),
                                color,
                            );
                        }

                        if close_button.on_hover_text("Close tab (⌘W)").clicked()
                            || body.middle_clicked()
                        {
                            close = Some(index);
                        } else if body.clicked() {
                            select = Some(index);
                        }
                        body.on_hover_text(&label);
                    }
                    ui.add_space(4.0);
                    if ui
                        .add(egui::Button::new("+").frame(false))
                        .on_hover_text("New tab (⌘T)")
                        .clicked()
                    {
                        new_tab = true;
                    }
                });
            });
        if let Some(index) = close {
            self.close_tab(index);
        } else if let Some(index) = select {
            self.select(index);
        }
        if new_tab {
            self.open_tab(None);
        }
    }

    fn address_bar(&mut self, ui: &mut Ui, style: &Style) {
        let (url, title, loading) = match self.active_tab() {
            Some(tab) => {
                let shared = tab.shared.borrow();
                (shared.url.clone(), shared.title.clone(), shared.loading)
            }
            None => Default::default(),
        };
        if !self.editing_address {
            self.address = if url == START_URL { String::new() } else { url };
        }
        let view = self.active_view();
        let can_back = view.is_some_and(|view| view.can_go_back().unwrap_or(false));
        let can_forward = view.is_some_and(|view| view.can_go_forward().unwrap_or(false));
        let has_view = view.is_some();
        let zoom = self
            .active_tab()
            .map_or(1.0, |tab| self.zoom_for(&tab.host()));

        let mut command = None;
        ui.horizontal(|ui| {
            ui.set_min_height(24.0);
            if ui
                .add_enabled(can_back, egui::Button::new("←"))
                .on_hover_text("Back (⌘[)")
                .clicked()
            {
                command = Some(Command::Back);
            }
            if ui
                .add_enabled(can_forward, egui::Button::new("→"))
                .on_hover_text("Forward (⌘])")
                .clicked()
            {
                command = Some(Command::Forward);
            }
            if ui
                .add_enabled(has_view, egui::Button::new("⟳"))
                .on_hover_text("Reload (⌘R)")
                .clicked()
            {
                command = Some(Command::Reload);
            }
            if (zoom - 1.0).abs() >= 0.001
                && ui
                    .button(format!("{:.0}%", zoom * 100.0))
                    .on_hover_text("Reset zoom (⌘0)")
                    .clicked()
            {
                command = Some(Command::ZoomReset);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if loading {
                    ui.add(egui::Spinner::new().size(14.0).color(style.accent));
                }
                let output = egui::TextEdit::singleline(&mut self.address)
                    .id_salt("browser-address")
                    .hint_text("Address or search")
                    .desired_width(ui.available_width())
                    .show(ui);
                let response = output.response.response.clone();
                self.address_id = Some(response.id);
                if self.focus_address {
                    self.focus_address = false;
                    self.editing_address = true;
                    response.request_focus();
                    let mut state = output.state;
                    let end = CCursor::new(self.address.chars().count());
                    state
                        .cursor
                        .set_char_range(Some(CCursorRange::two(CCursor::new(0), end)));
                    state.store(ui.ctx(), response.id);
                }
                if response.gained_focus() {
                    self.editing_address = true;
                }
                let submitted =
                    response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
                if response.lost_focus() {
                    self.editing_address = false;
                }
                if submitted
                    && let Some(target) = style::resolve_address(&self.address)
                    && let Some(tab) = self.tabs.get(self.active)
                {
                    tab.shared.borrow_mut().open = Some(target);
                    self.focus_page = true;
                }
                if !title.is_empty() {
                    response.on_hover_text(&title);
                }
            });
        });
        if let Some(command) = command {
            self.run(command, ui.ctx());
        }
    }

    fn sync_inner(&mut self, ctx: &egui::Context, window: &impl HasWindowHandle) {
        if self.failure.is_some() {
            return;
        }
        let new_tabs = self
            .new_tabs
            .try_borrow_mut()
            .map(|mut urls| std::mem::take(&mut *urls))
            .unwrap_or_default();
        for url in new_tabs {
            self.open_tab(Some(url));
        }

        let Some(page) = self.page else {
            self.release_keyboard();
            for view in self.tabs.iter().filter_map(|tab| tab.webview.as_ref()) {
                let _ = view.set_visible(false);
            }
            return;
        };
        for (index, tab) in self.tabs.iter().enumerate() {
            if index != self.active
                && let Some(view) = &tab.webview
            {
                let _ = view.set_visible(false);
            }
        }

        let scale = ctx.pixels_per_point();
        let bounds = wry::Rect {
            position: PhysicalPosition::new(
                (page.left() * scale).round() as i32,
                (page.top() * scale).round() as i32,
            )
            .into(),
            size: PhysicalSize::new(
                (page.width() * scale).round().max(1.0) as u32,
                (page.height() * scale).round().max(1.0) as u32,
            )
            .into(),
        };

        if self.monitor.is_none() {
            let repaint = ctx.clone();
            self.monitor = mac::KeyMonitor::install(
                self.intercept.clone(),
                self.caught.clone(),
                self.commands.clone(),
                move || repaint.request_repaint(),
            );
        }
        let active = self.active;
        if self
            .tabs
            .get(active)
            .is_some_and(|tab| tab.webview.is_none())
        {
            self.create(active, ctx, window, bounds);
        }
        let css = self.css.clone();
        let style = self.style.clone();
        let style_generation = self.style_generation;
        let zooms = self.zooms.clone();
        let mut save = false;
        let Some(tab) = self.tabs.get_mut(active) else {
            return;
        };
        let Some(view) = &tab.webview else {
            return;
        };
        let _ = view.set_bounds(bounds);
        let _ = view.set_visible(true);

        let host = tab.host();
        let zoom = zooms.get(&host).copied().unwrap_or(1.0);
        if tab.applied_zoom.as_ref() != Some(&(host.clone(), zoom)) {
            let _ = view.zoom(zoom);
            tab.applied_zoom = Some((host, zoom));
        }

        let mut restyle = false;
        if tab.style_generation != style_generation
            && let Some(style) = &style
        {
            mac::apply_style(view, style);
            let surface = style.surface;
            let _ = view.set_background_color((surface.r(), surface.g(), surface.b(), 255));
            tab.style_generation = style_generation;
            restyle = true;
        }

        let (open, page_restyle, crashed, changed) = {
            let mut shared = tab.shared.borrow_mut();
            (
                shared.open.take(),
                std::mem::take(&mut shared.restyle),
                std::mem::take(&mut shared.crashed),
                std::mem::take(&mut shared.changed),
            )
        };
        if let Some(target) = open {
            let _ = view.load_url(&target);
        }
        if restyle || page_restyle {
            let _ = view.evaluate_script(&style::apply_script(&css));
        }
        if crashed {
            let now = Instant::now();
            let looping = tab
                .last_crash
                .is_some_and(|last| now.duration_since(last) < CRASH_LOOP);
            tab.last_crash = Some(now);
            if looping {
                tab.crash_note = Some("This page keeps crashing.".to_owned());
                let _ = view.set_visible(false);
            } else {
                let _ = view.reload();
            }
            ctx.request_repaint();
        }
        if self.focus_page && !self.editing_address {
            let _ = view.focus();
            self.focus_page = false;
        }
        if changed {
            save = self
                .last_save
                .is_none_or(|last| last.elapsed() >= SAVE_EVERY);
        }
        if save {
            self.save_session();
        }
    }

    fn create(
        &mut self,
        index: usize,
        ctx: &egui::Context,
        window: &impl HasWindowHandle,
        bounds: wry::Rect,
    ) {
        let surface = self.style.as_ref().map_or((255, 255, 255, 255), |style| {
            let surface = style.surface;
            (surface.r(), surface.g(), surface.b(), 255)
        });
        let css = self.css.clone();
        let new_tabs = self.new_tabs.clone();
        let start_html = self.start_html.clone();
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };

        let on_load = {
            let shared = tab.shared.clone();
            let ctx = ctx.clone();
            move |event: PageLoadEvent, url: String| {
                if let Ok(mut shared) = shared.try_borrow_mut() {
                    shared.url = url;
                    match event {
                        PageLoadEvent::Started => shared.loading = true,
                        PageLoadEvent::Finished => {
                            shared.loading = false;
                            shared.restyle = true;
                            shared.changed = true;
                        }
                    }
                }
                ctx.request_repaint();
            }
        };
        let on_title = {
            let shared = tab.shared.clone();
            let ctx = ctx.clone();
            move |title: String| {
                if let Ok(mut shared) = shared.try_borrow_mut() {
                    shared.title = title;
                }
                ctx.request_repaint();
            }
        };
        let on_new_window = {
            let ctx = ctx.clone();
            move |url: String, _features| {
                if let Ok(mut new_tabs) = new_tabs.try_borrow_mut() {
                    new_tabs.push(url);
                }
                ctx.request_repaint();
                NewWindowResponse::Deny
            }
        };
        let on_crash = {
            let shared = tab.shared.clone();
            let ctx = ctx.clone();
            move || {
                if let Ok(mut shared) = shared.try_borrow_mut() {
                    shared.crashed = true;
                    shared.loading = false;
                }
                ctx.request_repaint();
            }
        };
        let start_page = move |_id: wry::WebViewId<'_>, _request: wry::http::Request<Vec<u8>>| {
            let html = start_html
                .lock()
                .map(|html| html.clone())
                .unwrap_or_default();
            wry::http::Response::builder()
                .header("Content-Type", "text/html; charset=utf-8")
                .body(std::borrow::Cow::Owned(html.into_bytes()))
                .unwrap_or_else(|_| wry::http::Response::new(std::borrow::Cow::Borrowed(&[][..])))
        };

        let restore = tab.restore.take().filter(|bytes| !bytes.is_empty());
        let mut builder = WebViewBuilder::new()
            .with_bounds(bounds)
            .with_background_color(surface)
            .with_initialization_script(style::apply_script(&css))
            .with_custom_protocol("camux".to_owned(), start_page)
            .with_on_page_load_handler(on_load)
            .with_document_title_changed_handler(on_title)
            .with_new_window_req_handler(on_new_window)
            .with_on_web_content_process_terminate_handler(on_crash)
            .with_back_forward_navigation_gestures(true)
            .with_accept_first_mouse(true)
            .with_hotkeys_zoom(true)
            .with_clipboard(true);
        if restore.is_none() {
            let url = tab.first_url.take().unwrap_or_else(|| START_URL.to_owned());
            if url == START_URL && !self.focus_page {
                self.focus_address = true;
            }
            builder = builder.with_url(url);
        }
        let view = match builder.build_as_child(window) {
            Ok(view) => view,
            Err(error) => {
                tab.crash_note = Some(format!("Could not open a web view: {error}"));
                return;
            }
        };
        if let Some(bytes) = restore {
            mac::restore_interaction_state(&view, &bytes);
            if view.url().is_ok_and(|url| url.is_empty()) {
                let _ = view.load_url(START_URL);
            }
        }
        tab.webview = Some(view);
    }

    fn zoom_for(&self, host: &str) -> f64 {
        self.zooms.get(host).copied().unwrap_or(1.0)
    }

    fn load_zooms(&mut self) {
        let Some(text) = self
            .session_path(ZOOM_FILE)
            .and_then(|path| std::fs::read_to_string(path).ok())
        else {
            return;
        };
        self.zooms = text
            .lines()
            .filter_map(|line| {
                let (host, zoom) = line.split_once('\t')?;
                let zoom: f64 = zoom.trim().parse().ok()?;
                (zoom.is_finite() && zoom > 0.0).then(|| (host.to_owned(), zoom))
            })
            .collect();
    }

    fn save_zooms(&self) {
        let Some(path) = self.session_path(ZOOM_FILE) else {
            return;
        };
        let mut hosts: Vec<_> = self.zooms.iter().collect();
        hosts.sort_by(|a, b| a.0.cmp(b.0));
        let text: String = hosts
            .into_iter()
            .map(|(host, zoom)| format!("{host}\t{zoom}\n"))
            .collect();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let partial = path.with_extension("partial");
        if std::fs::write(&partial, text).is_ok() {
            let _ = std::fs::rename(&partial, &path);
        }
    }

    fn session_path(&self, name: &str) -> Option<PathBuf> {
        self.state_dir.as_ref().map(|dir| dir.join(name))
    }

    /// Tabs from the last run, or one new tab.
    fn load_session(&mut self) {
        self.tabs.clear();
        self.active = 0;
        if let Some(bytes) = self
            .session_path(SESSION_FILE)
            .and_then(|path| std::fs::read(path).ok())
            && let Some((active, states)) = decode_session(&bytes)
        {
            for state in states {
                self.tabs.push(Tab::new(None, Some(state)));
            }
            self.active = active.min(self.tabs.len().saturating_sub(1));
        } else if let Some(state) = self
            .session_path(OLD_SESSION_FILE)
            .and_then(|path| std::fs::read(path).ok())
        {
            self.tabs.push(Tab::new(None, Some(state)));
        }
        if self.tabs.is_empty() {
            self.tabs.push(Tab::new(None, None));
        }
    }

    fn save_session(&mut self) {
        let Some(path) = self.session_path(SESSION_FILE) else {
            return;
        };
        if self.tabs.is_empty() {
            return;
        }
        let states: Vec<Vec<u8>> = self.tabs.iter().map(Tab::session_state).collect();
        self.last_save = Some(Instant::now());
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let partial = path.with_extension("partial");
        if std::fs::write(&partial, encode_session(self.active, &states)).is_ok() {
            let _ = std::fs::rename(&partial, &path);
        }
    }
}

/// Session file: magic, active tab, tab count, then each tab's state with
/// its length. All numbers are little-endian u32.
fn encode_session(active: usize, states: &[Vec<u8>]) -> Vec<u8> {
    let mut out = SESSION_MAGIC.to_vec();
    out.extend_from_slice(&(active as u32).to_le_bytes());
    out.extend_from_slice(&(states.len() as u32).to_le_bytes());
    for state in states {
        out.extend_from_slice(&(state.len() as u32).to_le_bytes());
        out.extend_from_slice(state);
    }
    out
}

fn decode_session(bytes: &[u8]) -> Option<(usize, Vec<Vec<u8>>)> {
    let mut rest = bytes.strip_prefix(SESSION_MAGIC.as_slice())?;
    let number = |rest: &mut &[u8]| -> Option<usize> {
        let (word, tail) = rest.split_first_chunk::<4>()?;
        *rest = tail;
        Some(u32::from_le_bytes(*word) as usize)
    };
    let active = number(&mut rest)?;
    let count = number(&mut rest)?;
    let mut states = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let length = number(&mut rest)?;
        let (state, tail) = rest.split_at_checked(length)?;
        rest = tail;
        states.push(state.to_vec());
    }
    Some((active, states))
}

/// The host and port of `url`, which page zoom is remembered by.
fn host_of(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_owned()
}
