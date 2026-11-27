use std::path::PathBuf;

use eframe::egui::{self, Align, Key, KeyboardShortcut, Layout, Modifiers, RichText};

use crate::code_map::CodeMap;
use crate::diagnostics::{self, Diagnostics};
use crate::editor::Editor;
use crate::github::GitHub;
use crate::inkling::Inkling;
use crate::terminal::Launch;
use crate::theme::{self, Palette, Theme};
use crate::tracker::{self, Tracker};
use crate::workspace::Workspace;

/// A panel that opens on the right side of the window. Several can be open at
/// once; they stack top to bottom.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    CodeMap,
    Editor,
    GitHub,
    Tracker,
    Diagnostics,
}

impl Menu {
    /// Toolbar order.
    const ALL: [Self; 5] = [
        Self::GitHub,
        Self::Editor,
        Self::CodeMap,
        Self::Tracker,
        Self::Diagnostics,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::CodeMap => "Code Map",
            Self::Editor => "Editor",
            Self::GitHub => "GitHub",
            Self::Tracker => "Tracker",
            Self::Diagnostics => "Diagnostics",
        }
    }

    fn shortcut(self) -> KeyboardShortcut {
        match self {
            Self::CodeMap => KeyboardShortcut::new(Modifiers::COMMAND, Key::I),
            Self::Editor => KeyboardShortcut::new(Modifiers::COMMAND, Key::U),
            Self::GitHub => KeyboardShortcut::new(Modifiers::COMMAND, Key::G),
            Self::Tracker => KeyboardShortcut::new(Modifiers::COMMAND, Key::O),
            Self::Diagnostics => KeyboardShortcut::new(Modifiers::COMMAND, Key::P),
        }
    }

    /// Position in [`Self::ALL`].
    fn index(self) -> usize {
        Self::ALL.iter().position(|menu| *menu == self).unwrap_or(0)
    }

    /// Default, narrowest and widest width of the panel.
    fn widths(self, viewport_width: f32) -> (f32, f32, f32) {
        match self {
            Self::CodeMap | Self::Editor | Self::GitHub => {
                let max = (viewport_width - 160.0).min(1400.0);
                let min = 400.0_f32.min(max);
                ((viewport_width * 0.47).clamp(min, max), min, max)
            }
            Self::Tracker => (
                tracker::panel::DEFAULT_WIDTH,
                tracker::panel::MIN_WIDTH,
                tracker::panel::MAX_WIDTH,
            ),
            Self::Diagnostics => (
                diagnostics::panel::MIN_WIDTH,
                diagnostics::panel::MIN_WIDTH,
                420.0,
            ),
        }
    }
}

const NEXT_THEME: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::L);
/// Key the chosen theme is saved under.
const THEME_KEY: &str = "theme";

/// How the app starts.
#[derive(Default)]
pub struct Options {
    /// A side menu to show from the start.
    pub open_menu: Option<Menu>,
    /// What terminals run. `Some` opens the workspace straight away; `None`
    /// starts with no terminal open and runs the login shell on demand.
    pub launch: Option<Launch>,
    /// Where the workspace is saved and restored from. `None` turns that off.
    pub state_file: Option<PathBuf>,
    /// Summarize each terminal with the local Inkling model.
    pub inkling: bool,
    /// Record active time, work and messages under `~/.camux/tracker`.
    pub tracker: bool,
}

pub struct CamuxApp {
    theme: Theme,
    diagnostics: Diagnostics,
    inkling: Option<Inkling>,
    tracker: Option<Tracker>,
    tracker_panel: tracker::panel::PanelState,
    workspace: Workspace,
    code_map: CodeMap,
    editor: Editor,
    github: GitHub,
    /// The menus open in the side panel, top to bottom in toolbar order.
    open: Vec<Menu>,
    /// What the side panel last showed. Kept while it is closed so the panel
    /// still has content to draw as it slides out.
    shown: Vec<Menu>,
    /// Share of the panel's height each menu takes when stacked, by
    /// position in [`Menu::ALL`].
    weights: [f32; Menu::ALL.len()],
}

impl CamuxApp {
    pub fn new(cc: &eframe::CreationContext<'_>, options: Options) -> Self {
        let Options {
            open_menu,
            launch,
            state_file,
            inkling,
            tracker,
        } = options;
        let inkling = inkling.then(|| Inkling::start(&cc.egui_ctx));
        let tracker = tracker.then(|| Tracker::start(&cc.egui_ctx)).flatten();
        crate::fonts::install(&cc.egui_ctx);
        let theme = saved_theme(cc.storage);
        theme::apply(&cc.egui_ctx, theme);
        let mut app = Self {
            theme,
            diagnostics: Diagnostics::new(),
            code_map: CodeMap::default(),
            editor: Editor::default(),
            github: GitHub::default(),
            workspace: Workspace::new(
                launch.clone().unwrap_or_default(),
                state_file,
                inkling.clone(),
            ),
            inkling,
            tracker,
            tracker_panel: tracker::panel::PanelState::default(),
            open: open_menu.into_iter().collect(),
            shown: vec![open_menu.unwrap_or(Menu::Diagnostics)],
            weights: [1.0; Menu::ALL.len()],
        };
        if launch.is_some() {
            app.workspace.start(&cc.egui_ctx);
        }
        if app.is_showing(Menu::CodeMap) {
            app.code_map.open(&cc.egui_ctx, &app.workspace);
        }
        app
    }

    /// Closes `menu` if it is showing, otherwise opens it alongside the
    /// menus already open.
    fn toggle(&mut self, menu: Menu, ctx: &egui::Context) {
        if self.is_showing(menu) {
            self.open.retain(|open| *open != menu);
        } else {
            self.show_menu(menu, ctx);
        }
    }

    /// Opens `menu` if it is not open already, keeping toolbar order.
    fn show_menu(&mut self, menu: Menu, ctx: &egui::Context) {
        if self.is_showing(menu) {
            return;
        }
        self.open.push(menu);
        self.open.sort_by_key(|open| open.index());
        if menu == Menu::CodeMap {
            self.code_map.open(ctx, &self.workspace);
        }
        if menu == Menu::GitHub {
            self.github.refresh();
        }
    }

    fn next_theme(&mut self, ctx: &egui::Context) {
        self.theme = self.theme.next();
        theme::apply(ctx, self.theme);
        // Widgets already laid out this frame still carry the old style.
        // Redo the frame so the whole window changes together.
        ctx.request_discard("theme changed");
    }

    fn is_showing(&self, menu: Menu) -> bool {
        self.open.contains(&menu)
    }

    /// The open menus one above the other. With more than one, each has a
    /// title bar to close it, and the lines between them can be dragged.
    fn stack(&mut self, ui: &mut egui::Ui, menus: &[Menu]) {
        const TITLE: f32 = 22.0;
        const GAP: f32 = 9.0;
        let palette = Palette::for_ui(ui);
        let area = ui.available_rect_before_wrap();
        ui.allocate_rect(area, egui::Sense::hover());
        let stacked = menus.len() > 1;
        let chrome = if stacked {
            menus.len() as f32 * TITLE + (menus.len() - 1) as f32 * GAP
        } else {
            0.0
        };
        let room = (area.height() - chrome).max(0.0);
        let total: f32 = menus.iter().map(|menu| self.weights[menu.index()]).sum();

        let mut top = area.top();
        let mut close = None;
        for (position, &menu) in menus.iter().enumerate() {
            if stacked {
                let bar = egui::Rect::from_min_size(
                    egui::pos2(area.left(), top),
                    egui::vec2(area.width(), TITLE),
                );
                let mut bar_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(bar)
                        .id_salt(("menu-title", menu.title()))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                bar_ui.label(RichText::new(menu.title()).strong().color(palette.text));
                bar_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let shortcut = ui.ctx().format_shortcut(&menu.shortcut());
                    if ui
                        .small_button("×")
                        .on_hover_text(format!("Close ({shortcut})"))
                        .clicked()
                    {
                        close = Some(menu);
                    }
                });
                top += TITLE;
            }

            let height = room * self.weights[menu.index()] / total.max(f32::EPSILON);
            let body = egui::Rect::from_min_size(
                egui::pos2(area.left(), top),
                egui::vec2(area.width(), height),
            );
            let mut body_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(body)
                    .id_salt(("menu-body", menu.title()))
                    .layout(Layout::top_down(Align::Min)),
            );
            body_ui.set_clip_rect(body.intersect(ui.clip_rect()));
            self.menu_body(&mut body_ui, menu);
            top += height;

            if let Some(&next) = menus.get(position + 1) {
                let gap = egui::Rect::from_min_size(
                    egui::pos2(area.left(), top),
                    egui::vec2(area.width(), GAP),
                );
                let line =
                    egui::Rect::from_center_size(gap.center(), egui::vec2(area.width(), 1.0));
                let drag = ui.interact(
                    gap,
                    ui.scope_id().with(("menu-divider", menu.title())),
                    egui::Sense::drag(),
                );
                if drag.hovered() || drag.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                }
                if drag.dragged() && room > 0.0 {
                    // Move height from one neighbour to the other, keeping
                    // each at least a tenth of the panel.
                    let moved = drag.drag_delta().y / room * total;
                    let (above, below) = (menu.index(), next.index());
                    let pair = self.weights[above] + self.weights[below];
                    let least = total * 0.1;
                    let new_above = (self.weights[above] + moved).clamp(least, pair - least);
                    self.weights[above] = new_above;
                    self.weights[below] = pair - new_above;
                }
                let color = if drag.hovered() || drag.dragged() {
                    palette.accent
                } else {
                    palette.baseline
                };
                ui.painter().rect_filled(line, 0, color);
                top += GAP;
            }
        }
        if let Some(menu) = close {
            self.open.retain(|open| *open != menu);
        }
    }

    fn menu_body(&mut self, ui: &mut egui::Ui, menu: Menu) {
        let scroll = || egui::ScrollArea::vertical().auto_shrink(false);
        match menu {
            Menu::CodeMap => self.code_map.ui(ui, &self.workspace),
            Menu::Editor => {
                let (sessions, active) = self.workspace.work_areas();
                let active = sessions.iter().position(|session| session.pane == active);
                self.editor.ui(ui, &sessions, active);
            }
            Menu::GitHub => self.github.ui(ui, &self.workspace),
            Menu::Tracker => {
                scroll().show(ui, |ui| {
                    tracker::panel::show(ui, self.tracker.as_ref(), &mut self.tracker_panel);
                });
            }
            Menu::Diagnostics => {
                scroll().show(ui, |ui| {
                    let inkling = self.inkling.as_ref().map(Inkling::status);
                    diagnostics::panel::show(ui, &self.diagnostics, inkling.as_ref());
                });
            }
        }
    }
}

/// The local date, day of the week and time, updated on the minute.
fn clock(ui: &mut egui::Ui, palette: &Palette) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = now.as_secs() as i64;
    ui.label(RichText::new(crate::format::date_time(seconds)).color(palette.text));
    ui.add_space(12.0);
    // Wake for the next minute even if nothing else happens.
    let into_minute = std::time::Duration::from_secs(now.as_secs() % 60)
        + std::time::Duration::from_nanos(u64::from(now.subsec_nanos()));
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_secs(60).saturating_sub(into_minute));
}

/// The theme chosen in an earlier run, or the default.
fn saved_theme(storage: Option<&dyn eframe::Storage>) -> Theme {
    storage
        .and_then(|storage| storage.get_string(THEME_KEY))
        .and_then(|key| Theme::from_key(&key))
        .unwrap_or_default()
}

impl eframe::App for CamuxApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.github.tick(&mut self.workspace);
        self.workspace.tick(ctx);
        let recaps = self.workspace.take_recaps();
        if let Some(tracker) = &self.tracker {
            let camux_front = ctx.input(|input| input.focused);
            tracker.observe(self.workspace.active_foreground_pid(), camux_front);
            for recap in recaps {
                tracker.recap(recap);
            }
        }
    }

    fn on_exit(&mut self) {
        self.workspace.save_now();
        if let Some(tracker) = &self.tracker {
            tracker.shutdown();
        }
        if let Some(inkling) = &self.inkling {
            inkling.shutdown();
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(THEME_KEY, self.theme.key().to_owned());
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if ui
            .ctx()
            .input_mut(|input| input.consume_shortcut(&NEXT_THEME))
        {
            self.next_theme(ui.ctx());
        }
        for menu in Menu::ALL {
            if ui
                .ctx()
                .input_mut(|input| input.consume_shortcut(&menu.shortcut()))
            {
                self.toggle(menu, ui.ctx());
            }
        }

        // Sampling only runs while the diagnostics menu is visible.
        if self.is_showing(Menu::Diagnostics)
            && let Some(wait) = self.diagnostics.tick()
        {
            ui.ctx().request_repaint_after(wait);
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            // Holding Command shows each button's shortcut beside its name.
            let command_held = ui.input(|input| input.modifiers.command);
            let caption = |title: &str, shortcut: &str| {
                if command_held {
                    format!("{title}  {shortcut}")
                } else {
                    title.to_owned()
                }
            };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for menu in Menu::ALL.into_iter().rev() {
                    let shortcut = ui.ctx().format_shortcut(&menu.shortcut());
                    let button = ui
                        .selectable_label(self.is_showing(menu), caption(menu.title(), &shortcut))
                        .on_hover_text(format!("Show or hide ({shortcut})"));
                    if button.clicked() {
                        self.toggle(menu, ui.ctx());
                    }
                }

                let shortcut = ui.ctx().format_shortcut(&NEXT_THEME);
                let title = format!("Theme: {}", self.theme.name());
                let button = ui
                    .button(caption(&title, &shortcut))
                    .on_hover_text(format!("Next theme ({shortcut})"));
                if button.clicked() {
                    self.next_theme(ui.ctx());
                }

                // The rest of the bar: the date and time, then what the keys
                // do in action mode.
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let palette = Palette::for_ui(ui);
                    clock(ui, &palette);
                    if let Some(hint) = self.workspace.mode_hint() {
                        let hint = RichText::new(hint).color(palette.text);
                        ui.add(egui::Label::new(hint).truncate());
                    }
                });
            });
        });

        // The panel is as wide as its widest menu needs; each combination of
        // open menus keeps its own width.
        let mut panel_open = !self.open.is_empty();
        if panel_open {
            self.shown = self.open.clone();
        }
        let shown = self.shown.clone();
        let viewport = ui.ctx().content_rect().width();
        let (mut default_width, mut min_width, mut max_width) = (0.0_f32, 0.0_f32, 0.0_f32);
        for menu in &shown {
            let (default, min, max) = menu.widths(viewport);
            default_width = default_width.max(default);
            min_width = min_width.max(min);
            max_width = max_width.max(max);
        }
        let panel_key = shown
            .iter()
            .map(|menu| match menu {
                Menu::CodeMap => "code-map-sidebar",
                _ => menu.title(),
            })
            .collect::<Vec<_>>()
            .join("+");
        egui::Panel::right(("menu", panel_key))
            .frame(theme::menu_frame(ui))
            .resizable(true)
            .default_size(default_width.clamp(min_width, max_width.max(min_width)))
            .size_range(min_width..=max_width.max(min_width))
            .show_collapsible(ui, &mut panel_open, |ui| self.stack(ui, &shown));

        // A file chosen in the code map opens in the editor, which takes the
        // code map's place.
        if let Some(path) = self.code_map.take_edit_request() {
            self.editor.open(path);
            self.show_menu(Menu::Editor, ui.ctx());
            ui.ctx().request_repaint();
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Palette::for_ui(ui).plane))
            .show(ui, |ui| self.workspace.ui(ui));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Duration;

    use eframe::Storage as _;
    use eframe::egui::vec2;
    use egui_kittest::kittest::Queryable as _;
    use egui_kittest::{Harness, HarnessBuilder};

    use super::*;

    fn options(
        open_menu: Option<Menu>,
        launch: Option<Launch>,
        state_file: Option<PathBuf>,
    ) -> Options {
        Options {
            open_menu,
            launch,
            state_file,
            inkling: false,
            tracker: false,
        }
    }

    fn launch(open_menu: Option<Menu>) -> Harness<'static, CamuxApp> {
        ready(
            Harness::builder()
                .with_size(vec2(760.0, 420.0))
                .build_eframe(|cc| CamuxApp::new(cc, options(open_menu, None, None))),
        )
    }

    /// The harness picks its own light or dark base after the app is built,
    /// which the real window never does. Put the app's theme back.
    fn ready(harness: Harness<'static, CamuxApp>) -> Harness<'static, CamuxApp> {
        theme::apply(&harness.ctx, harness.state().theme);
        harness
    }

    #[derive(Default)]
    struct MemoryStorage(HashMap<String, String>);

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn chosen_theme_survives_a_restart() {
        let mut storage = MemoryStorage::default();
        assert_eq!(saved_theme(Some(&storage)), Theme::default());

        let mut harness = launch(None);
        harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
        harness.run();
        eframe::App::save(harness.state_mut(), &mut storage);
        assert_eq!(saved_theme(Some(&storage)), Theme::HighContrast);

        storage.set_string(THEME_KEY, "not-a-theme".to_owned());
        assert_eq!(saved_theme(Some(&storage)), Theme::default());
    }

    #[test]
    fn cmd_l_cycles_through_every_theme() {
        let mut harness = launch(None);
        let mut seen = vec![harness.state().theme];
        for _ in 0..Theme::ALL.len() {
            harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
            harness.run();
            seen.push(harness.state().theme);
        }
        assert_eq!(seen[..Theme::ALL.len()], Theme::ALL);
        assert_eq!(seen[Theme::ALL.len()], Theme::ALL[0]);
        harness.get_by_label("Theme: White");
    }

    #[test]
    fn cmd_p_opens_and_closes_diagnostics() {
        let mut harness = launch(None);
        assert!(!harness.state().is_showing(Menu::Diagnostics));

        harness.key_press_modifiers(Modifiers::COMMAND, Key::P);
        harness.run();
        assert!(harness.state().is_showing(Menu::Diagnostics));

        harness.key_press_modifiers(Modifiers::COMMAND, Key::P);
        harness.run();
        assert!(!harness.state().is_showing(Menu::Diagnostics));
    }

    #[test]
    fn theme_button_advances_the_theme() {
        let mut harness = launch(None);
        harness.get_by_label("Theme: White").click();
        harness.run();
        assert_eq!(harness.state().theme, Theme::HighContrast);
    }

    /// A theme change must repaint everything in the same frame: egui's own
    /// widgets as well as the parts this app paints itself.
    #[test]
    fn theme_change_is_complete_in_one_frame() {
        let mut harness = launch(None);
        harness.run();

        // Deliver the key press and look at that very frame; `key_press_*`
        // would spread the press over several frames.
        harness.input_mut().events.push(egui::Event::Key {
            key: Key::L,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        });
        harness.step();
        assert_eq!(harness.state().theme, Theme::HighContrast);

        // A point in the empty main area, which egui fills with the window
        // background.
        let point = egui::pos2(20.0, 200.0);
        let background = Theme::HighContrast.palette().plane;
        let fill = harness.output().shapes.iter().rev().find_map(|shape| {
            let egui::Shape::Rect(rect) = &shape.shape else {
                return None;
            };
            (shape.clip_rect.contains(point) && rect.rect.contains(point) && rect.fill.a() > 0)
                .then_some(rect.fill)
        });
        assert_eq!(fill, Some(background));
    }

    #[test]
    fn code_map_shows_file_imports_in_the_right_side_panel() {
        let parent = scratch("code-map");
        let directory = parent.join("session-project");
        std::fs::write(
            parent.join("parent-only.ts"),
            "export const parent = true;\n",
        )
        .unwrap();
        for folder in ["code_map", "workspace"] {
            std::fs::create_dir_all(directory.join("src").join(folder)).unwrap();
        }
        std::fs::write(directory.join("launch.sh"), "#!/bin/sh\n").unwrap();
        let description = "Draws the code map and shows how modules depend on each other.";
        std::fs::write(
            directory.join("src/code_map/mod.rs"),
            format!("//! {description}\nuse crate::workspace::Workspace;\n"),
        )
        .unwrap();
        std::fs::write(
            directory.join("src/workspace/mod.rs"),
            "//! Runs the terminal workspace.\npub struct Workspace;\n",
        )
        .unwrap();

        let mut launch = Launch::command("/bin/cat", &[]);
        launch.working_directory = Some(directory.clone());
        let state_file = Some(parent.join("state.json"));
        let mut harness = ready(
            Harness::builder()
                .with_size(vec2(1180.0, 760.0))
                .with_step_dt(1.0 / 60.0)
                .with_max_steps(20)
                .build_eframe(|cc| CamuxApp::new(cc, options(None, Some(launch), state_file))),
        );
        let theme = harness.get_by_label("Theme: White").rect();
        let map = harness.get_by_label("Code Map").rect();
        let tracker = harness.get_by_label("Tracker").rect();
        assert!(theme.right() < map.left() && map.right() < tracker.left());
        harness.get_by_label("Code Map").click();
        harness.step();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while harness.query_by_label("src").is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "project scan did not finish"
            );
            harness.step();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(harness.state().is_showing(Menu::CodeMap));
        harness.run();

        let location = |harness: &Harness<'_, CamuxApp>, label: &str, on_face: bool| {
            harness.output().shapes.iter().rev().find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else {
                    return None;
                };
                (text.galley.text() == label && (!on_face || text.galley.mesh_bounds.min.x < 0.0))
                    .then(|| text.pos + text.galley.mesh_bounds.center().to_vec2())
            })
        };
        let pointer = |position, pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let click = |harness: &mut Harness<'_, CamuxApp>, position| {
            harness.event(egui::Event::PointerMoved(position));
            harness.event(pointer(position, true));
            harness.event(pointer(position, false));
            harness.run();
        };
        let src = location(&harness, "src", true).unwrap();
        click(&mut harness, src);
        harness.get_by_label("Close details");
        assert_eq!(location(&harness, "src", true), Some(src));
        click(&mut harness, src);
        assert!(harness.query_by_label("Close details").is_none());
        let files = harness
            .output()
            .shapes
            .iter()
            .filter(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.text() == "mod.rs" && text.galley.mesh_bounds.min.x < 0.0)
            })
            .count();
        assert_eq!(files, 2, "both module children must be on the canvas");
        let shapes = &harness.output().shapes;
        let file = shapes
            .iter()
            .rposition(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "mod.rs"
                && text.galley.mesh_bounds.min.x < 0.0)
            })
            .unwrap();
        let dots = shapes
            .iter()
            .position(|shape| matches!(&shape.shape, egui::Shape::Circle(dot) if dot.radius == 1.1))
            .unwrap();
        assert!(
            dots > file,
            "folder outlines should draw in front of the file cards"
        );
        assert!(
            harness.output().shapes.windows(3).any(|labels| {
                matches!((&labels[0].shape, &labels[1].shape, &labels[2].shape),
                    (egui::Shape::Text(title), egui::Shape::Text(detail), egui::Shape::Text(footer))
                        if title.galley.text() == "mod.rs"
                        && title.galley.job.halign == Align::Min
                        && detail.galley.text() == description
                        && detail.galley.job.halign == Align::Min
                        && detail.galley.rows.len() > 1
                        && detail.pos.y > title.pos.y
                        && footer.galley.job.halign == Align::Max
                        && footer.galley.text().starts_with("2L")
                        && footer.galley.text().contains('C')
                        && footer.galley.text().contains('U')
                        && footer.pos.y > detail.pos.y)
            }),
            "the file face should show a title, wrapped text and a right-aligned metadata footer"
        );

        let page_text = |harness: &Harness<'_, CamuxApp>| {
            harness
                .output()
                .shapes
                .windows(3)
                .find_map(|labels| {
                    let (
                        egui::Shape::Text(title),
                        egui::Shape::Text(body),
                        egui::Shape::Text(footer),
                    ) = (&labels[0].shape, &labels[1].shape, &labels[2].shape)
                    else {
                        return None;
                    };
                    if title.galley.text() != "mod.rs" || body.galley.text() != description {
                        return None;
                    }
                    let fingerprint = |text: &egui::epaint::TextShape| {
                        text.galley
                            .rows
                            .iter()
                            .map(|row| row.glyphs.iter().map(|glyph| glyph.chr).collect::<String>())
                            .collect::<Vec<_>>()
                    };
                    let glyph = &body.galley.rows[0].visuals.mesh.vertices;
                    Some((
                        [fingerprint(title), fingerprint(body), fingerprint(footer)],
                        glyph[0].pos.distance(glyph[1].pos),
                    ))
                })
                .unwrap()
        };
        let (initial_rows, initial_glyph) = page_text(&harness);
        let anchor = location(&harness, "code_map", true).unwrap();
        let before = location(&harness, "workspace", true)
            .unwrap()
            .distance(anchor);
        harness.event(egui::Event::PointerMoved(anchor));
        harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 80.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        });
        harness.step();
        let after = location(&harness, "workspace", true)
            .unwrap()
            .distance(anchor);
        assert!(
            location(&harness, "code_map", true)
                .unwrap()
                .distance(anchor)
                < 8.0
        );
        assert!(after > before + 5.0);
        let (zoomed_rows, zoomed_glyph) = page_text(&harness);
        assert_eq!(zoomed_rows, initial_rows);
        assert!((zoomed_glyph - initial_glyph).abs() < 0.01);

        harness.get_by_label("Reset view").click();
        harness.run();

        let edge = location(&harness, "1 import", false).unwrap();
        click(&mut harness, edge);
        harness.get_by_label("File-to-file imports");
        harness.get_by_label("src/code_map/mod.rs:2 → src/workspace/mod.rs");
        harness.get_by_label("2  use crate::workspace::Workspace;");
        assert!(location(&harness, "workspace", true).is_some());
        harness.get_by_label("Close details").click();
        harness.run();

        let module = location(&harness, "code_map", true).unwrap();
        harness.event(egui::Event::PointerMoved(module));
        harness.event(pointer(module, true));
        harness.run();
        let moved = module + vec2(53.0, -24.0);
        harness.event(egui::Event::PointerMoved(moved));
        harness.run();
        harness.event(pointer(moved, false));
        harness.run();
        let rotated = location(&harness, "code_map", true).unwrap();
        assert!(rotated.distance(module) > 5.0);
        assert_eq!(page_text(&harness).0, initial_rows);
        assert!(harness.query_by_label("Close details").is_none());
        click(&mut harness, rotated);
        assert_eq!(location(&harness, "code_map", true), Some(rotated));
        click(&mut harness, rotated);
        harness.get_by_label("Up").click();
        harness.run();
        let module = location(&harness, "code_map", true).unwrap();
        click(&mut harness, module);
        click(&mut harness, module);
        harness.get_by_label("mod.rs").click();
        harness.run();
        harness.get_by_label("Source");
        harness.get_by_label(&format!("   1  //! {description}"));

        click(&mut harness, egui::pos2(100.0, 220.0));
        type_line(&mut harness, "terminal-is-active");
        wait_for_screen(&mut harness, "terminal focus", |screen| {
            screen.contains("terminal-is-active")
        });
        assert!(harness.state().is_showing(Menu::CodeMap));

        // Diagnostics opens alongside the map and closes without touching it.
        harness.key_press_modifiers(Modifiers::COMMAND, Key::P);
        harness.run();
        assert!(harness.state().is_showing(Menu::Diagnostics));
        assert!(harness.state().is_showing(Menu::CodeMap));
        harness.key_press_modifiers(Modifiers::COMMAND, Key::P);
        harness.run();
        assert!(!harness.state().is_showing(Menu::Diagnostics));
        assert!(harness.state().is_showing(Menu::CodeMap));
        harness.get_by_label("Source");

        // Refresh the terminal's work area, as CAMUX does during autosave.
        harness.state().workspace.save_now();
        assert!(
            harness
                .state()
                .workspace
                .work_areas()
                .0
                .iter()
                .any(|area| area.folder == directory)
        );
        harness.step();
        harness.get_by_label("Follow latest");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while harness.query_by_label("launch.sh").is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the map should follow the session folder"
            );
            harness.step();
            std::thread::sleep(Duration::from_millis(15));
        }
        harness.run();
        harness.get_by_label("Up").click();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while harness.query_by_label("parent-only.ts").is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "Up should load the session folder's parent"
            );
            harness.step();
            std::thread::sleep(Duration::from_millis(15));
        }
        harness.run();
        harness.get_by_label("parent-only.ts");
        harness.key_press_modifiers(Modifiers::COMMAND, Key::I);
        harness.run();
        assert!(!harness.state().is_showing(Menu::CodeMap));
        std::fs::remove_dir_all(parent).unwrap();
    }

    /// Steps the app until its session's screen satisfies `done`.
    fn wait_for_screen(
        harness: &mut Harness<'static, CamuxApp>,
        what: &str,
        done: impl Fn(&str) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            harness.step();
            let screen = harness
                .state()
                .workspace
                .active_session()
                .expect("a session is running")
                .screen_text();
            if done(&screen) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}; screen:\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn launch_program(script: &str) -> Harness<'static, CamuxApp> {
        program_harness(script, Harness::builder())
    }

    fn program_harness(
        script: &str,
        builder: HarnessBuilder<CamuxApp>,
    ) -> Harness<'static, CamuxApp> {
        let launch = Launch::command("/bin/sh", &["-c", script]);
        ready(
            builder
                .with_size(vec2(760.0, 420.0))
                .build_eframe(|cc| CamuxApp::new(cc, options(None, Some(launch), None))),
        )
    }

    #[test]
    fn typing_in_the_window_reaches_the_program() {
        let mut harness = launch_program("read line; echo \"got:$line\"; sleep 5");
        harness.run();
        harness.event(egui::Event::Text("hi there".to_owned()));
        harness.key_press(Key::Enter);
        wait_for_screen(&mut harness, "the reply", |screen| {
            screen.contains("got:hi there")
        });
        harness.get_by_label("No review yet");
    }

    #[test]
    fn app_shortcuts_are_not_typed_into_the_program() {
        let mut harness = launch_program("read line; echo \"got:[$line]\"; sleep 5");
        harness.run();
        harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
        harness.key_press_modifiers(Modifiers::COMMAND, Key::P);
        harness.key_press(Key::Enter);
        wait_for_screen(&mut harness, "the reply", |screen| screen.contains("got:"));
        let screen = harness
            .state()
            .workspace
            .active_session()
            .unwrap()
            .screen_text();
        assert!(screen.contains("got:[]"), "{screen}");
        assert_eq!(harness.state().theme, Theme::HighContrast);
    }

    #[test]
    fn an_ended_session_can_be_restarted() {
        // Exits the first time it runs and stays up the second, so the check
        // after the restart does not race the program ending again.
        let directory = scratch("restart");
        let marker = directory.join("ran-once");
        let script = format!("if [ -e {marker:?} ]; then cat; else touch {marker:?}; exit 7; fi");
        let mut harness = launch_program(&script);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while harness
            .state()
            .workspace
            .active_session()
            .unwrap()
            .exit()
            .is_none()
        {
            assert!(std::time::Instant::now() < deadline, "program did not exit");
            harness.step();
            std::thread::sleep(Duration::from_millis(20));
        }
        harness.run();
        harness.get_by_label("ended (exit code 7)");

        harness.get_by_label("Restart").click();
        harness.run();
        assert!(
            harness
                .state()
                .workspace
                .active_session()
                .unwrap()
                .exit()
                .is_none()
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// Ctrl+B followed by `key`, which may be a character such as `%`.
    fn action(harness: &mut Harness<'static, CamuxApp>, key: &str) {
        harness.key_press_modifiers(Modifiers::CTRL, Key::B);
        harness.event(egui::Event::Text(key.to_owned()));
        harness.run();
    }

    fn type_line(harness: &mut Harness<'static, CamuxApp>, text: &str) {
        harness.event(egui::Event::Text(text.to_owned()));
        harness.key_press(Key::Enter);
    }

    #[test]
    fn github_tab_opens_session_pull_requests_and_restores_links() {
        let directory = scratch("github-tab");
        let details = |title: &str| {
            serde_json::json!({
                "title": title,
                "body": "Keep pull request links when reopening a workspace.",
                "state": "OPEN",
                "isDraft": false,
                "author": { "login": "octocat" },
                "baseRefName": "main",
                "headRefName": "session-restore",
                "reviewDecision": "REVIEW_REQUIRED",
                "createdAt": "2026-11-26T19:00:00Z",
                "updatedAt": "2026-11-26T20:00:00Z",
                "totalCommentsCount": 1,
                "checks": { "state": "SUCCESS", "count": 2 },
                "stack": { "position": 2, "size": 3 },
                "assignees": ["renan"],
                "labels": ["ui"],
                "additions": 13,
                "deletions": 2,
                "changedFiles": 1,
                "files": [{ "path": "src/workspace/state.rs" }]
            })
        };
        let workspace = |menu| {
            let state = directory.join("state.json");
            let mut launch = Launch::command("/bin/cat", &[]);
            launch.working_directory = Some(directory.clone());
            ready(
                Harness::builder()
                    .with_size(vec2(900.0, 500.0))
                    .build_eframe(move |cc| {
                        let mut app = CamuxApp::new(cc, options(menu, Some(launch), Some(state)));
                        app.github.preview_unread("acme/widgets", &[37]);
                        for (number, title) in [
                            (12, "Normalize pull request links"),
                            (18, "Filter pull requests by session"),
                            (37, "Improve session restore"),
                        ] {
                            let url = format!("https://github.com/acme/widgets/pull/{number}");
                            app.github.preview_details(&url, details(title));
                        }
                        app
                    }),
            )
        };
        let mut harness = workspace(None);
        harness.run();
        type_line(
            &mut harness,
            "https://github.com/acme/widgets/pull/12 https://github.com/acme/widgets/pull/18",
        );
        wait_for_screen(&mut harness, "the first session's links", |screen| {
            screen.contains("/pull/18")
        });
        action(&mut harness, "%");
        type_line(&mut harness, "https://github.com/acme/widgets/pull/37");
        wait_for_screen(&mut harness, "the second link", |screen| {
            screen.contains("/pull/37")
        });

        harness.get_by_label("GitHub").click();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            harness.step();
            if harness.query_by_label("Linked pull requests (3)").is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "all three linked PRs should be counted"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        // Branch lookups can keep repainting after a click has been handled.
        harness.get_by_label_contains("Session 1 ·").click();
        harness.step();
        harness.get_by_label("Linked pull requests (2)");
        harness.get_by_label_contains("#12 · acme/widgets");
        harness.get_by_label_contains("#18 · acme/widgets");
        assert!(harness.query_by_label_contains("#37 · acme/widgets").is_none());

        harness.get_by_label_contains("Session 2 ·").click();
        harness.step();
        harness.get_by_label("Linked pull requests (1)");
        harness.get_by_label_contains("#37 · acme/widgets · octocat opened");
        harness.get_by_label_contains("Review required · 1 comment · Checks passed (2)");
        harness.get_by_label_contains("Stack 2 of 3");
        harness.get_by_label_contains("Assigned to renan · ui · 1 file · Updated 2026-11-26 · Unread");
        assert!(harness.query_by_label_contains("#12 · acme/widgets").is_none());

        harness.get_by_label_contains("#37 · acme/widgets").click();
        harness.step();
        harness.get_by_label("Improve session restore");
        harness.get_by_label("src/workspace/state.rs");
        harness.get_by_label("Open on GitHub ↗");

        harness.get_by_label("All sessions").click();
        harness.step();
        harness.get_by_label("Linked pull requests (3)");
        harness.get_by_label_contains("#12 · acme/widgets");
        harness.get_by_label_contains("#37 · acme/widgets");

        harness.state().workspace.save_now();
        drop(harness);
        let mut restored = workspace(Some(Menu::GitHub));
        restored.step();
        restored.get_by_label_contains("Session 2 ·").click();
        restored.step();
        restored.get_by_label("Linked pull requests (1)");
        restored.get_by_label_contains("#37 · acme/widgets");
        assert!(restored.query_by_label_contains("#12 · acme/widgets").is_none());
        drop(restored);
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn screens(harness: &Harness<'static, CamuxApp>) -> Vec<String> {
        harness
            .state()
            .workspace
            .sessions()
            .iter()
            .map(|session| session.screen_text())
            .collect()
    }

    #[test]
    fn ctrl_b_percent_splits_side_by_side() {
        let mut harness = launch_program("cat");
        harness.run();
        action(&mut harness, "%");

        let workspace = &harness.state().workspace;
        assert_eq!(workspace.pane_count(), 2);
        assert!(!workspace.is_stacked());
        // The new pane is on the right and has the keyboard.
        assert_eq!(workspace.active_index(), Some(1));

        type_line(&mut harness, "hello");
        wait_for_screen(&mut harness, "the echo", |screen| screen.contains("hello"));
        let first = &screens(&harness)[0];
        assert!(!first.contains("hello"), "{first}");
        // Neither the prefix nor the command key was typed into a program.
        for screen in screens(&harness) {
            assert!(!screen.contains('%') && !screen.contains("^B"), "{screen}");
        }
    }

    #[test]
    fn ctrl_b_quote_stacks_the_new_pane_below() {
        let mut harness = launch_program("cat");
        harness.run();
        action(&mut harness, "\"");

        let workspace = &harness.state().workspace;
        assert_eq!(workspace.pane_count(), 2);
        assert!(workspace.is_stacked());
        assert_eq!(workspace.active_index(), Some(1));
    }

    #[test]
    fn ctrl_b_space_switches_between_side_by_side_and_stacked() {
        let mut harness = launch_program("cat");
        harness.run();
        action(&mut harness, "%");
        assert!(!harness.state().workspace.is_stacked());

        action(&mut harness, " ");
        assert!(harness.state().workspace.is_stacked());
        assert_eq!(harness.state().workspace.pane_count(), 2);

        action(&mut harness, " ");
        assert!(!harness.state().workspace.is_stacked());

        // The space was a command, not input: typing still starts a clean line.
        type_line(&mut harness, "after");
        wait_for_screen(&mut harness, "the echo", |screen| screen.contains("after"));
        for screen in screens(&harness) {
            assert!(
                screen.lines().all(|line| !line.starts_with(' ')),
                "{screen:?}"
            );
        }
    }

    #[test]
    fn ctrl_b_arrow_moves_to_the_neighbouring_pane() {
        let mut harness = launch_program("cat");
        harness.run();
        action(&mut harness, "%");
        assert_eq!(harness.state().workspace.active_index(), Some(1));

        harness.key_press_modifiers(Modifiers::CTRL, Key::B);
        harness.key_press(Key::ArrowLeft);
        harness.run();
        assert_eq!(harness.state().workspace.active_index(), Some(0));

        type_line(&mut harness, "typed on the left");
        wait_for_screen(&mut harness, "the echo", |screen| {
            screen.contains("typed on the left")
        });
        let right = &screens(&harness)[1];
        assert!(!right.contains("typed on the left"), "{right}");
    }

    #[test]
    fn ctrl_b_x_closes_a_pane_only_when_confirmed() {
        let mut harness = launch_program("cat");
        harness.run();
        action(&mut harness, "%");

        action(&mut harness, "x");
        harness.get_by_label_contains("Close this terminal?");
        harness.event(egui::Event::Text("n".to_owned()));
        harness.run();
        assert_eq!(harness.state().workspace.pane_count(), 2);

        action(&mut harness, "x");
        harness.event(egui::Event::Text("y".to_owned()));
        harness.run();
        assert_eq!(harness.state().workspace.pane_count(), 1);
        assert_eq!(harness.state().workspace.active_index(), Some(0));
    }

    #[test]
    fn a_pane_closes_when_its_program_ends() {
        let mut harness = launch_program("read line");
        harness.run();
        action(&mut harness, "%");
        assert_eq!(harness.state().workspace.pane_count(), 2);

        // Enter completes `read`, so the program in the active pane exits.
        harness.key_press(Key::Enter);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while harness.state().workspace.pane_count() > 1 {
            assert!(std::time::Instant::now() < deadline, "pane did not close");
            harness.step();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn ctrl_b_twice_sends_one_to_the_program() {
        let mut harness = launch_program("cat");
        harness.run();
        harness.key_press_modifiers(Modifiers::CTRL, Key::B);
        harness.key_press_modifiers(Modifiers::CTRL, Key::B);
        // The terminal echoes the control character as ^B.
        wait_for_screen(&mut harness, "the echoed prefix", |screen| {
            screen.contains("^B")
        });
        assert_eq!(harness.state().workspace.pane_count(), 1);
    }

    #[test]
    fn action_mode_is_announced_in_the_toolbar() {
        let mut harness = launch_program("cat");
        harness.run();
        harness.key_press_modifiers(Modifiers::CTRL, Key::B);
        harness.run();
        harness.get_by_label_contains("Action:");

        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.query_by_label_contains("Action:").is_none());
    }

    /// A fresh directory for one test's saved state.
    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("camux-app-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        // The form `pwd` prints, with symlinks resolved.
        directory.canonicalize().unwrap()
    }

    /// The app with every pane running `script`, saving to `state_file`.
    fn launch_saved(script: &str, state_file: &std::path::Path) -> Harness<'static, CamuxApp> {
        let launch = Launch::command("/bin/sh", &["-c", script]);
        let state_file = Some(state_file.to_owned());
        ready(
            Harness::builder()
                .with_size(vec2(760.0, 420.0))
                .build_eframe(|cc| CamuxApp::new(cc, options(None, Some(launch), state_file))),
        )
    }

    const CONVERSATION: &str = "cccde66a-bf9f-455f-a70e-2c2f82a3dd3c";

    #[test]
    fn layout_and_focus_survive_a_restart() {
        let directory = scratch("layout");
        let state_file = directory.join("state.json");
        {
            let mut harness = launch_saved("cat", &state_file);
            harness.run();
            action(&mut harness, "%");
            action(&mut harness, " ");
            harness.key_press_modifiers(Modifiers::CTRL, Key::B);
            harness.key_press(Key::ArrowUp);
            harness.run();
            let workspace = &harness.state().workspace;
            assert!(workspace.is_stacked());
            assert_eq!(workspace.active_index(), Some(0));
            workspace.save_now();
        }

        let mut harness = launch_saved("cat", &state_file);
        harness.run();
        let workspace = &harness.state().workspace;
        assert_eq!(workspace.pane_count(), 2);
        assert!(workspace.is_stacked());
        assert_eq!(workspace.active_index(), Some(0));

        // The restored active pane has the keyboard.
        type_line(&mut harness, "typed after restart");
        wait_for_screen(&mut harness, "the echo", |screen| {
            screen.contains("typed after restart")
        });
        let second = &screens(&harness)[1];
        assert!(!second.contains("typed after restart"), "{second}");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_restart_reopens_each_directory_and_resumes_its_program() {
        let directory = scratch("resume");
        let (first, second) = (directory.join("one"), directory.join("two"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let state_file = directory.join("state.json");
        // Written out literally: this is the on-disk format.
        let state = format!(
            r#"{{
                "version": 1,
                "active": 2,
                "layout": {{"split": {{
                    "id": 3, "direction": "right", "ratio": 0.5,
                    "first": {{"pane": 1}}, "second": {{"pane": 2}}
                }}}},
                "panes": [
                    {{"id": 1, "directory": {first:?},
                      "resume": {{"claude": {{"session": "{CONVERSATION}"}}}}}},
                    {{"id": 2, "directory": {second:?}, "resume": null}}
                ]
            }}"#
        );
        std::fs::write(&state_file, state).unwrap();

        // Each pane leaves a file where it starts; `cat` echoes what is typed
        // in. (Printing the directory instead would depend on how a long path
        // wraps in a narrow pane.)
        let mut harness = launch_saved("touch started-here; cat", &state_file);
        let resume = format!("claude --resume {CONVERSATION}");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            harness.step();
            let screens = screens(&harness);
            if screens[0].contains(&resume)
                && first.join("started-here").exists()
                && second.join("started-here").exists()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "panes were not restored: {screens:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let screens = screens(&harness);
        assert!(!screens[1].contains("claude"), "{}", screens[1]);

        // A save taken before the program is seen running keeps the resume.
        harness.state().workspace.save_now();
        let saved = std::fs::read_to_string(&state_file).unwrap();
        assert!(saved.contains(CONVERSATION), "{saved}");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_program_is_not_resumed_if_its_directory_is_gone() {
        let directory = scratch("gone");
        let state_file = directory.join("state.json");
        let state = format!(
            r#"{{"version": 1, "active": 1, "layout": {{"pane": 1}},
                "panes": [{{"id": 1, "directory": "/no/such/directory",
                            "resume": {{"claude": {{"session": "{CONVERSATION}"}}}}}}]}}"#
        );
        std::fs::write(&state_file, state).unwrap();

        let mut harness = launch_saved("printf ready; cat", &state_file);
        wait_for_screen(&mut harness, "the pane", |screen| screen.contains("ready"));
        let screen = &screens(&harness)[0];
        assert!(!screen.contains("claude"), "{screen}");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_damaged_state_file_starts_a_fresh_workspace() {
        let directory = scratch("damaged");
        let state_file = directory.join("state.json");
        std::fs::write(&state_file, "{ not a workspace").unwrap();

        let mut harness = launch_saved("cat", &state_file);
        harness.run();
        assert_eq!(harness.state().workspace.pane_count(), 1);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn saving_records_where_each_pane_is() {
        let directory = scratch("where");
        let state_file = directory.join("state.json");
        let mut harness = launch_saved("printf ready; cat", &state_file);
        wait_for_screen(&mut harness, "the pane", |screen| screen.contains("ready"));
        harness.state().workspace.save_now();

        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
        // Panes start in the home directory unless told otherwise.
        let home = std::env::home_dir().unwrap();
        assert_eq!(saved["panes"][0]["directory"], home.to_str().unwrap());
        assert_eq!(saved["panes"][0]["resume"], serde_json::Value::Null);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// Runs the real model on a terminal full of session-like output and
    /// renders the window while it works and once the summary is in. Loads
    /// the model (about 14 GB of memory) if it is not already running:
    /// `CAMUX_PREVIEW_DIR=/some/dir cargo test render_review_preview -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn render_review_preview() {
        let dir = std::env::var_os("CAMUX_PREVIEW_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("camux-preview"));
        std::fs::create_dir_all(&dir).expect("preview directory is writable");

        let script = r#"
cat <<'LOG'
> fix the flaky session restore test

I'll look at the failing test first.

  Read src/app.rs (lines 640-700)
  Bash(cargo test a_restart_reopens)
    test app::tests::a_restart_reopens_each_directory ... FAILED
    panes were not restored: ["claude --resume cccde66a", "/private/tmp/two"]

The test printed each pane's directory and compared screen text, but a long
path wraps differently in a narrow pane. I replaced the screen check with a
marker file written by each pane.

  Edit src/app.rs
  Bash(cargo test)
    test result: ok. 91 passed; 0 failed; 6 ignored

All 91 tests pass now, and the suite was stable over 8 consecutive runs.
LOG
cat
"#;
        let launch = Launch::command("/bin/sh", &["-c", script]);
        let mut harness = ready(
            Harness::builder()
                .with_size(vec2(900.0, 460.0))
                .wgpu()
                .build_eframe(|cc| {
                    let mut options = options(Some(Menu::Diagnostics), Some(launch), None);
                    options.inkling = true;
                    CamuxApp::new(cc, options)
                }),
        );

        let started = std::time::Instant::now();
        let mut captured_working = false;
        loop {
            let ctx = harness.ctx.clone();
            harness.state_mut().workspace.tick(&ctx);
            harness.step();
            let (summary, error) = harness.state().workspace.reviews()[0].clone();
            let status = harness.state().inkling.as_ref().unwrap().status();
            if !captured_working && status.state == crate::inkling::State::Working {
                harness
                    .render()
                    .expect("window renders")
                    .save(dir.join("review-working.png"))
                    .unwrap();
                captured_working = true;
            }
            if let Some(summary) = summary {
                println!("SUMMARY after {:.0?}: {summary}", started.elapsed());
                println!("STATUS: {status:?}");
                break;
            }
            if let Some(error) = error {
                panic!("review failed after {:.0?}: {error}", started.elapsed());
            }
            assert!(
                started.elapsed() < Duration::from_secs(420),
                "no summary: {status:?}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        harness.run();
        harness
            .render()
            .expect("window renders")
            .save(dir.join("review-done.png"))
            .unwrap();
    }

    /// Renders the pane header with its indicators, for visual review:
    /// `CAMUX_PREVIEW_DIR=/some/dir cargo test render_header_preview -- --ignored`
    #[test]
    #[ignore]
    fn render_header_preview() {
        let dir = std::env::var_os("CAMUX_PREVIEW_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("camux-preview"));
        std::fs::create_dir_all(&dir).expect("preview directory is writable");

        let script =
            "printf 'Opened https://github.com/acme/widgets/pull/482 for review\\nready\\n'; cat";
        let mut harness = program_harness(script, Harness::builder().wgpu());
        harness.run();
        action(&mut harness, "%");
        action(&mut harness, "\"");
        wait_for_screen(&mut harness, "the panes", |screen| screen.contains("ready"));
        for theme in ["white", "obsidian", "night"] {
            while harness.state().theme.key() != theme {
                harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
                harness.run();
            }
            let workspace = &mut harness.state_mut().workspace;
            workspace.preview_review(0, "Codebase 3D visualization research", true, false);
            workspace.preview_review(1, "Session host architecture selection", false, true);
            workspace.preview_review(2, "Flaky session restore test fix", true, true);
            harness.step();
            harness
                .render()
                .expect("window renders")
                .save(dir.join(format!("header-{theme}.png")))
                .expect("preview image is saved");
        }
    }

    /// Renders a three-pane layout to PNG files, one per theme, for visual
    /// review:
    /// `CAMUX_PREVIEW_DIR=/some/dir cargo test render_split_preview -- --ignored`
    #[test]
    #[ignore]
    fn render_split_preview() {
        let dir = std::env::var_os("CAMUX_PREVIEW_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("camux-preview"));
        std::fs::create_dir_all(&dir).expect("preview directory is writable");

        let mut harness =
            program_harness("printf 'pane ready\\n$ '; cat", Harness::builder().wgpu());
        harness.run();
        action(&mut harness, "%");
        action(&mut harness, "\"");
        type_line(&mut harness, "typed in the active pane");
        wait_for_screen(&mut harness, "the echo", |screen| {
            screen.contains("typed in")
        });
        for _ in Theme::ALL {
            harness.run();
            let name = format!("split-{}.png", harness.state().theme.key());
            harness
                .render()
                .expect("window renders")
                .save(dir.join(name))
                .expect("preview image is saved");
            harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
        }
    }

    /// Renders a terminal showing colors, styles and box drawing to PNG
    /// files, one per theme, for visual review:
    /// `CAMUX_PREVIEW_DIR=/some/dir cargo test render_terminal_preview -- --ignored`
    #[test]
    #[ignore]
    fn render_terminal_preview() {
        let dir = std::env::var_os("CAMUX_PREVIEW_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("camux-preview"));
        std::fs::create_dir_all(&dir).expect("preview directory is writable");

        let script = r#"
printf 'plain \033[1mbold\033[0m \033[2mdim\033[0m \033[3mitalic\033[0m \033[4munderline\033[0m \033[9mstrike\033[0m \033[7minverse\033[0m\n'
for c in 0 1 2 3 4 5 6 7; do printf "\033[3${c}m color$c \033[0m"; done; printf '\n'
for c in 0 1 2 3 4 5 6 7; do printf "\033[9${c}m brite$c \033[0m"; done; printf '\n'
for c in 1 2 3 4 5 6; do printf "\033[4${c}m  bg$c  \033[0m"; done; printf '\n'
printf '\033[38;2;215;119;87mtruecolor orange\033[0m \033[38;5;141mindexed 141\033[0m\n'
printf '╭──────────────╮\n│ box drawing  │ ▐▛███▜▌ ⏺ ✻ ⎿ → ✓\n╰──────────────╯\n'
printf 'wide: 日本語 ok | accents: café naïve\n'
ls -la / | head -4
printf 'READY $ typed text'
sleep 5
"#;
        // Match the real app: characters the bundled font lacks come from
        // system fonts, and anything still missing draws as a box.
        let launch = Launch::command("/bin/sh", &["-c", script]);
        let harness = Harness::builder()
            .with_size(vec2(760.0, 420.0))
            .allow_missing_glyphs()
            .wgpu()
            .build_eframe(|cc| {
                let system_fonts = egui_system_font_provider::SystemFontProvider::new();
                cc.egui_ctx
                    .add_font_provider(std::sync::Arc::new(system_fonts));
                CamuxApp::new(cc, options(None, Some(launch), None))
            });
        let mut harness = ready(harness);
        wait_for_screen(&mut harness, "the script output", |screen| {
            screen.contains("READY")
        });
        for _ in Theme::ALL {
            harness.run();
            let name = format!("terminal-{}.png", harness.state().theme.key());
            harness
                .render()
                .expect("window renders")
                .save(dir.join(name))
                .expect("preview image is saved");
            harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
        }
    }

    /// Renders the whole window to PNG files, one per theme, for visual review:
    /// `CAMUX_PREVIEW_DIR=/some/dir cargo test render_app_preview -- --ignored`
    #[test]
    #[ignore]
    fn render_app_preview() {
        let dir = std::env::var_os("CAMUX_PREVIEW_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("camux-preview"));
        std::fs::create_dir_all(&dir).expect("preview directory is writable");

        let mut harness = ready(
            Harness::builder()
                .with_size(vec2(760.0, 420.0))
                .wgpu()
                .build_eframe(|cc| CamuxApp::new(cc, options(Some(Menu::Diagnostics), None, None))),
        );
        harness.run();
        // Let the sampler take its first reading so the menu has content.
        std::thread::sleep(crate::diagnostics::SAMPLE_INTERVAL + Duration::from_millis(100));
        for _ in Theme::ALL {
            harness.run();
            let name = format!("app-{}.png", harness.state().theme.key());
            harness
                .render()
                .expect("window renders")
                .save(dir.join(name))
                .expect("preview image is saved");
            harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
        }
    }
}
