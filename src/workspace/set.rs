//! The workspaces: separate groups of terminals, one on screen at a time.
//!
//! Cmd+1 to Cmd+9 or a click on a tab in the toolbar moves between them, and
//! a double click renames one. Programs in the workspaces that are not
//! showing keep running, and are still saved and summarized.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers, Rect, RichText, Ui, pos2};

use super::state::{self, SavedList, SavedWorkspace};
use super::{Attention, Workspace};
use crate::inkling::Inkling;
use crate::terminal::Launch;
use crate::theme::Palette;
use crate::tracker::Recap;

/// Cmd plus each of these shows the workspace in that position.
const KEYS: [Key; 9] = [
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
/// Cmd+< and Cmd+>. Those characters are Shift with comma and period, and
/// have no key of their own; Shift is allowed, not required.
const PREVIOUS_PANE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma);
const NEXT_PANE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Period);
/// Pane ids of the workspace with key `k` start at `k * IDS + 1`, so no two
/// workspaces share an id.
const IDS: u32 = 100_000;
/// Longest name a workspace can be given, in characters.
const NAME_LIMIT: usize = 24;

struct Entry {
    /// Stays with the workspace for good; names its saved file.
    key: u32,
    /// Empty until the user names it.
    name: String,
    workspace: Workspace,
}

/// A tab's name while it is being typed.
struct Renaming {
    key: u32,
    text: String,
    /// The field has been given the keyboard.
    focused: bool,
}

pub struct Workspaces {
    launch: Launch,
    /// Where the first workspace is saved; the others and the list of them
    /// are kept beside it. `None` turns saving off.
    state_file: Option<PathBuf>,
    inkling: Option<Inkling>,
    /// In tab order; never empty.
    entries: Vec<Entry>,
    /// Position of the workspace on screen.
    current: usize,
    next_key: u32,
    renaming: Option<Renaming>,
}

impl Workspaces {
    pub fn shortcut_help(ctx: &egui::Context) -> Vec<(&'static str, String)> {
        let first_workspace = KeyboardShortcut::new(Modifiers::COMMAND, KEYS[0]);
        let suggestion_keys = super::SUGGESTION_KEYS
            .map(|key| ctx.format_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, key)));
        vec![
            (
                "Switch workspace or create the next one",
                format!("{}–9", ctx.format_shortcut(&first_workspace)),
            ),
            (
                "Previous terminal pane",
                ctx.format_shortcut(&PREVIOUS_PANE),
            ),
            ("Next terminal pane", ctx.format_shortcut(&NEXT_PANE)),
            ("Send suggestion 1, 2, or 3", suggestion_keys.join(" / ")),
        ]
    }

    /// The workspaces listed beside `state_file`, or a single one. Nothing
    /// runs until [`Self::start`].
    pub fn new(launch: Launch, state_file: Option<PathBuf>, inkling: Option<Inkling>) -> Self {
        let saved = state_file
            .as_deref()
            .and_then(|file| state::load_list(&list_file(file)));
        let (listed, current, next_key) = match saved {
            Some(list) => (list.workspaces, list.current, list.next_key),
            // The first workspace keeps the file camux has always saved to.
            None => (
                vec![SavedWorkspace {
                    key: 0,
                    name: String::new(),
                }],
                0,
                1,
            ),
        };
        let mut set = Self {
            launch,
            state_file,
            inkling,
            entries: Vec::new(),
            current: 0,
            next_key,
            renaming: None,
        };
        for saved in listed {
            let entry = set.entry(saved.key, saved.name);
            set.entries.push(entry);
        }
        set.current = set
            .entries
            .iter()
            .position(|entry| entry.key == current)
            .unwrap_or(0);
        set
    }

    fn entry(&self, key: u32, name: String) -> Entry {
        let file = self
            .state_file
            .as_deref()
            .map(|file| workspace_file(file, key));
        let workspace = Workspace::new(self.launch.clone(), file, self.inkling.clone())
            .with_first_id(key * IDS + 1);
        Entry {
            key,
            name,
            workspace,
        }
    }

    /// Starts every workspace: its saved terminals, or one new terminal.
    pub fn start(&mut self, ctx: &egui::Context) {
        for (position, entry) in self.entries.iter_mut().enumerate() {
            entry.workspace.start(ctx);
            if position != self.current {
                entry.workspace.set_hidden(true);
            }
        }
    }

    /// The workspace on screen.
    pub fn current(&self) -> &Workspace {
        &self.entries[self.current].workspace
    }

    pub fn current_mut(&mut self) -> &mut Workspace {
        &mut self.entries[self.current].workspace
    }

    /// Background upkeep for every workspace, showing or not.
    pub fn tick(&mut self, ctx: &egui::Context, palette: &Palette) {
        for (position, entry) in self.entries.iter_mut().enumerate() {
            if position != self.current {
                entry.workspace.poll_hidden(ctx, palette);
            }
            entry.workspace.tick(ctx);
        }
    }

    /// Summaries written since the last call, in any workspace.
    pub fn take_recaps(&mut self) -> Vec<Recap> {
        self.entries
            .iter_mut()
            .flat_map(|entry| entry.workspace.take_recaps())
            .collect()
    }

    /// Writes everything to disk now. For when the app is about to quit.
    pub fn save_now(&self) {
        for entry in &self.entries {
            entry.workspace.save_now();
        }
        self.save_list();
    }

    fn save_list(&self) {
        let Some(file) = &self.state_file else {
            return;
        };
        let workspaces = self
            .entries
            .iter()
            .map(|entry| SavedWorkspace {
                key: entry.key,
                name: entry.name.clone(),
            })
            .collect();
        let list = SavedList::new(self.entries[self.current].key, self.next_key, workspaces);
        let _ = state::save_list(&list_file(file), &list);
    }

    /// Cmd+1 to Cmd+9: shows the workspace in that position. The number one
    /// past the last workspace opens a new one. Cmd+< and Cmd+> move between
    /// the panes of the workspace on screen.
    pub fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        for (index, key) in super::SUGGESTION_KEYS.into_iter().enumerate() {
            let shortcut = KeyboardShortcut::new(Modifiers::COMMAND, key);
            if ctx.input_mut(|input| input.consume_shortcut(&shortcut)) {
                self.current_mut().use_suggestion(index);
            }
        }
        for (shortcut, forward) in [(PREVIOUS_PANE, false), (NEXT_PANE, true)] {
            if ctx.input_mut(|input| input.consume_shortcut(&shortcut)) {
                self.current_mut().cycle_pane(forward);
            }
        }
        let pressed = ctx.input_mut(|input| {
            KEYS.iter().position(|key| {
                input.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, *key))
            })
        });
        match pressed {
            Some(position) if position < self.entries.len() => self.select(position),
            Some(position) if position == self.entries.len() => self.add(ctx),
            _ => {}
        }
    }

    fn select(&mut self, position: usize) {
        if position >= self.entries.len() {
            return;
        }
        self.renaming = None;
        if position == self.current {
            self.current_mut().take_keyboard();
            return;
        }
        self.current_mut().set_hidden(true);
        self.current = position;
        self.current_mut().set_hidden(false);
        self.save_list();
    }

    /// Opens a new workspace with one terminal and shows it.
    fn add(&mut self, ctx: &egui::Context) {
        if self.next_key >= state::MAX_KEY {
            return;
        }
        let key = self.next_key;
        self.next_key += 1;
        // Anything left under this key is not this workspace's to restore.
        if let Some(file) = &self.state_file {
            let _ = std::fs::remove_file(workspace_file(file, key));
        }
        let mut entry = self.entry(key, String::new());
        entry.workspace.start(ctx);
        entry.workspace.set_hidden(true);
        self.entries.push(entry);
        self.select(self.entries.len() - 1);
        // `select` saves only when the workspace on screen changes.
        self.save_list();
    }

    /// Closes a workspace, ending the programs in it. The last one stays.
    fn close(&mut self, position: usize) {
        if self.entries.len() < 2 || position >= self.entries.len() {
            return;
        }
        let closed = self.entries.remove(position);
        if let Some(file) = &self.state_file {
            let _ = std::fs::remove_file(workspace_file(file, closed.key));
        }
        self.renaming = None;
        if position < self.current {
            self.current -= 1;
        } else if position == self.current {
            self.current = position.min(self.entries.len() - 1);
            self.current_mut().set_hidden(false);
        }
        self.save_list();
    }

    fn rename(&mut self, key: u32, name: &str) {
        let name: String = name.trim().chars().take(NAME_LIMIT).collect();
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key)
            && entry.name != name
        {
            entry.name = name;
            self.save_list();
        }
    }

    /// The tabs: one per workspace, then a button for a new one.
    pub fn tabs(&mut self, ui: &mut Ui) {
        let palette = Palette::for_ui(ui);
        let count = self.entries.len();
        let mut select = None;
        let mut close = None;
        let mut start_renaming = None;
        // The name to keep, or `None` to leave the old one.
        let mut finished: Option<Option<String>> = None;

        for (position, entry) in self.entries.iter().enumerate() {
            let number = position + 1;
            if let Some(renaming) = self
                .renaming
                .as_mut()
                .filter(|renaming| renaming.key == entry.key)
            {
                ui.label(RichText::new(number.to_string()).color(palette.text));
                let mut field = egui::TextEdit::singleline(&mut renaming.text)
                    .desired_width(96.0)
                    .char_limit(NAME_LIMIT)
                    .hint_text("Name")
                    .show(ui);
                if !renaming.focused {
                    renaming.focused = true;
                    field.response.request_focus();
                    // Typing replaces the old name.
                    let everything = egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(renaming.text.chars().count()),
                    );
                    field.state.cursor.set_char_range(Some(everything));
                    field.state.store(ui.ctx(), field.response.id);
                } else if field.response.lost_focus() {
                    let cancelled = ui.input(|input| input.key_pressed(Key::Escape));
                    finished = Some((!cancelled).then(|| renaming.text.clone()));
                }
                continue;
            }

            let label = if entry.name.is_empty() {
                number.to_string()
            } else {
                format!("{number} {}", entry.name)
            };
            let showing = position == self.current;
            let mut hover = match KEYS.get(position) {
                Some(key) => {
                    let shortcut = KeyboardShortcut::new(Modifiers::COMMAND, *key);
                    format!("Show ({})", ui.ctx().format_shortcut(&shortcut))
                }
                None => "Show".to_owned(),
            };
            hover.push_str("\nDouble-click to rename");
            let tab = ui.selectable_label(showing, label).on_hover_text(hover);
            if !showing {
                attention_marks(ui, tab.rect, entry.workspace.attention(), &palette);
            }
            // A click to show the workspace followed at once by a double
            // click counts as a triple click.
            if tab.double_clicked() || tab.triple_clicked() {
                start_renaming = Some(entry.key);
            } else if tab.clicked() {
                select = Some(position);
            }
            tab.context_menu(|ui| {
                if ui.button("Rename").clicked() {
                    start_renaming = Some(entry.key);
                    ui.close();
                }
                ui.add_enabled_ui(count > 1, |ui| {
                    ui.menu_button("Close workspace", |ui| {
                        let terminals = match entry.workspace.pane_count() {
                            1 => "1 terminal".to_owned(),
                            panes => format!("{panes} terminals"),
                        };
                        if ui.button(format!("End {terminals} and close")).clicked() {
                            close = Some(position);
                            ui.close();
                        }
                    });
                });
            });
        }

        let hover = match KEYS.get(count) {
            Some(key) => {
                let shortcut = KeyboardShortcut::new(Modifiers::COMMAND, *key);
                format!("New workspace ({})", ui.ctx().format_shortcut(&shortcut))
            }
            None => "New workspace".to_owned(),
        };
        let add = ui
            .button(RichText::new("+").color(palette.text_secondary))
            .on_hover_text(hover)
            .clicked();

        if let Some(name) = finished {
            if let (Some(name), Some(renaming)) = (name, &self.renaming) {
                self.rename(renaming.key, &name);
            }
            self.renaming = None;
            self.current_mut().take_keyboard();
        }
        if let Some(position) = select {
            self.select(position);
        }
        if let Some(key) = start_renaming {
            let text = self
                .entries
                .iter()
                .find(|entry| entry.key == key)
                .map(|entry| entry.name.clone())
                .unwrap_or_default();
            self.renaming = Some(Renaming {
                key,
                text,
                focused: false,
            });
        }
        if let Some(position) = close {
            self.close(position);
        }
        if add {
            self.add(ui.ctx());
        }
    }
}

/// Marks at a tab's top right corner for what waits in a workspace that is
/// not showing: yellow for a question, blinking orange for a finished task.
fn attention_marks(ui: &Ui, tab: Rect, attention: Attention, palette: &Palette) {
    const RADIUS: f32 = 2.5;
    let mut center = pos2(tab.right() - RADIUS, tab.top() + RADIUS);
    if attention.needs_input {
        ui.painter().circle_filled(center, RADIUS, palette.warning);
        center.x -= RADIUS * 2.0 + 1.0;
    }
    if attention.finished {
        // In step with the mark on the pane: half a second lit, half dim.
        let phase = ui.input(|input| input.time).fract();
        let orange = palette.series[1];
        let color = if phase < 0.5 {
            orange
        } else {
            orange.gamma_multiply(0.25)
        };
        ui.painter().circle_filled(center, RADIUS, color);
        let until_change = 0.5 - phase % 0.5;
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(until_change + 0.01));
    }
}

/// Where the list of workspaces is kept: beside the first workspace's file.
fn list_file(state_file: &Path) -> PathBuf {
    state_file.with_file_name("workspaces.json")
}

/// Where the workspace with `key` is saved. The first keeps `state_file`
/// itself, which is all camux saved before there were several.
fn workspace_file(state_file: &Path, key: u32) -> PathBuf {
    if key == 0 {
        state_file.to_owned()
    } else {
        state_file.with_file_name(format!("workspaces/{key}.json"))
    }
}
