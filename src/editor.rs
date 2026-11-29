//! The editor menu: text files in tabs, with line numbers, saving, and
//! reloading when a file changes on disk (an agent editing it, say).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Align, FontId, Galley, Key, KeyboardShortcut, Label, Layout, Modifiers, RichText,
    TextBuffer, Ui, text::LayoutJob,
};

use crate::theme::Palette;
use crate::workspace::WorkArea;

/// Larger files open read-only: editing them would be slow.
const MAX_EDITABLE: u64 = 2 * 1024 * 1024;
/// Larger files are not opened at all.
const MAX_SIZE: u64 = 16 * 1024 * 1024;
/// How often open files are checked for changes on disk.
const DISK_CHECK: Duration = Duration::from_secs(2);
pub(crate) const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);

struct Document {
    path: PathBuf,
    text: String,
    /// The text as last read or written, to tell whether there are changes.
    saved: String,
    /// The file's modification time when last read or written.
    modified: Option<SystemTime>,
    read_only: bool,
    /// The file changed on disk while there were unsaved changes here.
    conflict: bool,
    error: Option<String>,
}

impl Document {
    fn read(path: PathBuf) -> Result<Self, String> {
        let metadata = std::fs::metadata(&path).map_err(|error| error.to_string())?;
        if metadata.is_dir() {
            return Err("That is a folder, not a file".to_owned());
        }
        if metadata.len() > MAX_SIZE {
            return Err(format!(
                "The file is {}; files over {} are not opened",
                crate::format::bytes(metadata.len()),
                crate::format::bytes(MAX_SIZE)
            ));
        }
        let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
        let text = String::from_utf8(bytes).map_err(|_| "Not a text file".to_owned())?;
        Ok(Self {
            path,
            saved: text.clone(),
            text,
            modified: metadata.modified().ok(),
            read_only: metadata.len() > MAX_EDITABLE,
            conflict: false,
            error: None,
        })
    }

    fn name(&self) -> String {
        self.path
            .file_name()
            .map_or_else(|| self.path.display().to_string(), |name| {
                name.to_string_lossy().into_owned()
            })
    }

    fn dirty(&self) -> bool {
        self.text != self.saved
    }

    fn save(&mut self) {
        match std::fs::write(&self.path, &self.text) {
            Ok(()) => {
                self.saved = self.text.clone();
                self.modified = modified(&self.path);
                self.conflict = false;
                self.error = None;
            }
            Err(error) => self.error = Some(format!("Could not save: {error}")),
        }
    }

    fn reload(&mut self) {
        match Self::read(self.path.clone()) {
            Ok(fresh) => *self = fresh,
            Err(error) => self.error = Some(error),
        }
    }

    /// Picks up changes made on disk. Unsaved changes here are never
    /// overwritten; the conflict is shown instead.
    fn check_disk(&mut self) {
        let now = modified(&self.path);
        if now.is_none() || now == self.modified {
            return;
        }
        if self.dirty() {
            self.conflict = true;
        } else {
            self.reload();
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

#[derive(Default)]
pub struct Editor {
    documents: Vec<Document>,
    active: usize,
    /// The path typed into the open field.
    path: String,
    /// Why the last open failed.
    error: Option<String>,
    /// A tab with unsaved changes waiting for its close to be confirmed.
    confirm_close: Option<usize>,
    next_disk_check: Option<Instant>,
}

impl Editor {
    /// Opens `path` in a tab, or switches to its tab if it is open already.
    pub fn open(&mut self, path: PathBuf) {
        if let Some(index) = self.documents.iter().position(|document| document.path == path) {
            self.active = index;
            self.error = None;
            return;
        }
        match Document::read(path.clone()) {
            Ok(document) => {
                self.documents.push(document);
                self.active = self.documents.len() - 1;
                self.error = None;
            }
            Err(error) => self.error = Some(format!("{}: {error}", path.display())),
        }
        self.confirm_close = None;
    }

    fn close(&mut self, index: usize) {
        self.documents.remove(index);
        self.confirm_close = None;
        if self.active >= index && self.active > 0 {
            self.active -= 1;
        }
    }

    /// The editor, with the files each session has changed listed beside it.
    pub fn ui(&mut self, ui: &mut Ui, sessions: &[WorkArea], active_session: Option<usize>) {
        let palette = Palette::for_ui(ui);
        let mut pick = None;
        egui::Panel::left("editor_sessions")
            .resizable(true)
            .default_size(220.0)
            .size_range(140.0..=480.0)
            .show(ui, |ui| {
                pick = self.sessions(ui, &palette, sessions, active_session);
            });
        if let Some(path) = pick {
            self.open(path);
        }
        egui::CentralPanel::default().show(ui, |ui| self.main(ui, &palette));
    }

    /// One fold per session, holding the files it changed, newest first.
    /// Returns a file that was clicked.
    fn sessions(
        &self,
        ui: &mut Ui,
        palette: &Palette,
        sessions: &[WorkArea],
        active_session: Option<usize>,
    ) -> Option<PathBuf> {
        let mut pick = None;
        let open_path = self.documents.get(self.active).map(|document| &document.path);
        ui.label(RichText::new("Sessions").color(palette.text).strong());
        ui.add_space(2.0);
        if sessions.iter().all(|session| session.files.is_empty()) {
            ui.label(
                RichText::new("No session has changed a file yet.")
                    .color(palette.text_secondary)
                    .small(),
            );
        }
        egui::ScrollArea::vertical()
            .id_salt("editor_sessions_scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                for (index, session) in sessions.iter().enumerate() {
                    // A plain shell with nothing edited has nothing to list.
                    let agent = ["claude", "codex"]
                        .iter()
                        .any(|program| session.label.starts_with(program));
                    if !agent && session.files.is_empty() {
                        continue;
                    }
                    let id = ui.scope_id().with(("editor_session", index, &session.root));
                    let title = session.topic.as_deref().unwrap_or(&session.label);
                    let header = |ui: &mut Ui| {
                        let mut text = RichText::new(format!("{} · {title}", index + 1))
                            .color(palette.text);
                        if active_session == Some(index) {
                            text = text.strong();
                        }
                        ui.add(Label::new(text).truncate().selectable(false))
                            .on_hover_text(session.header());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(session.files.len().to_string())
                                    .color(palette.text_secondary)
                                    .small(),
                            );
                        });
                    };
                    crate::tracker::panel::fold_open(ui, id, true, header, |ui| {
                        if session.files.is_empty() {
                            ui.label(
                                RichText::new("No files changed")
                                    .color(palette.text_secondary)
                                    .small(),
                            );
                        }
                        for file in &session.files {
                            let name = file
                                .file_name()
                                .map_or_else(|| file.display().to_string(), |name| {
                                    name.to_string_lossy().into_owned()
                                });
                            let folder = file
                                .parent()
                                .map(|parent| {
                                    parent
                                        .strip_prefix(&session.root)
                                        .unwrap_or(parent)
                                        .display()
                                        .to_string()
                                })
                                .unwrap_or_default();
                            let mut job = LayoutJob::default();
                            let body = egui::TextStyle::Body.resolve(ui.style());
                            job.append(
                                &name,
                                0.0,
                                egui::TextFormat::simple(body.clone(), palette.text),
                            );
                            if !folder.is_empty() {
                                job.append(
                                    &folder,
                                    6.0,
                                    egui::TextFormat::simple(
                                        FontId::proportional(body.size - 1.5),
                                        palette.text_secondary,
                                    ),
                                );
                            }
                            let background = ui.painter().add(egui::Shape::Noop);
                            job.wrap.max_rows = 1;
                            job.wrap.break_anywhere = true;
                            job.wrap.max_width = ui.available_width();
                            let selected = open_path == Some(file);
                            let row = ui
                                .add(
                                    Label::new(job)
                                        .truncate()
                                        .selectable(false)
                                        .sense(egui::Sense::click()),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(file.display().to_string());
                            let highlight = if selected {
                                Some(ui.visuals().selection.bg_fill.gamma_multiply(0.3))
                            } else if row.hovered() {
                                Some(ui.visuals().widgets.hovered.weak_bg_fill)
                            } else {
                                None
                            };
                            if let Some(fill) = highlight {
                                let rect = row.rect.expand2(egui::vec2(3.0, 1.0));
                                ui.painter().set(
                                    background,
                                    egui::Shape::rect_filled(rect, 3.0, fill),
                                );
                            }
                            if row.clicked() {
                                pick = Some(file.clone());
                            }
                        }
                    });
                }
            });
        pick
    }

    fn main(&mut self, ui: &mut Ui, palette: &Palette) {

        if self.next_disk_check.is_none_or(|due| Instant::now() >= due) {
            self.next_disk_check = Some(Instant::now() + DISK_CHECK);
            for document in &mut self.documents {
                document.check_disk();
            }
        }
        ui.ctx().request_repaint_after(DISK_CHECK);

        if ui.is_enabled()
            && ui.input_mut(|input| input.consume_shortcut(&SAVE))
            && let Some(document) = self.documents.get_mut(self.active)
            && !document.read_only
        {
            document.save();
        }

        self.open_row(ui);
        if let Some(error) = &self.error {
            ui.label(RichText::new(error).color(palette.critical));
        }
        if self.documents.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "No file open. Enter a path above, or double-click a file in the Code Map.",
                )
                .color(palette.text_secondary),
            );
            return;
        }
        self.tabs(ui, palette);
        ui.separator();
        self.active = self.active.min(self.documents.len() - 1);
        let document = &mut self.documents[self.active];
        document_header(ui, palette, document);
        ui.separator();
        body(ui, palette, document);
    }

    fn open_row(&mut self, ui: &mut Ui) {
        let mut open = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                open = ui.button("Open").clicked();
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.path)
                        .desired_width(ui.available_width())
                        .hint_text("/path/to/file")
                        .id_salt("editor_path"),
                );
                open |= field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            });
        });
        let value = self.path.trim();
        if open && !value.is_empty() {
            let path = value
                .strip_prefix("~/")
                .and_then(|rest| std::env::home_dir().map(|home| home.join(rest)))
                .unwrap_or_else(|| PathBuf::from(value));
            self.open(path);
        }
    }

    fn tabs(&mut self, ui: &mut Ui, palette: &Palette) {
        let mut select = None;
        let mut close = None;
        egui::ScrollArea::horizontal()
            .id_salt("editor_tabs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (index, document) in self.documents.iter().enumerate() {
                        let mut name = document.name();
                        if document.dirty() {
                            name.push_str(" •");
                        }
                        let tab = ui
                            .selectable_label(index == self.active, name)
                            .on_hover_text(document.path.display().to_string());
                        if tab.clicked() {
                            select = Some(index);
                        }
                        if tab.middle_clicked() {
                            close = Some(index);
                        }
                        let confirming = self.confirm_close == Some(index);
                        let label = if confirming { "Discard changes?" } else { "×" };
                        let button = ui
                            .small_button(RichText::new(label).color(if confirming {
                                palette.critical
                            } else {
                                palette.text_secondary
                            }))
                            .on_hover_text("Close");
                        if button.clicked() {
                            close = Some(index);
                        }
                    }
                });
            });
        if let Some(index) = select {
            self.active = index;
            self.confirm_close = None;
        }
        if let Some(index) = close {
            if self.documents[index].dirty() && self.confirm_close != Some(index) {
                self.confirm_close = Some(index);
            } else {
                self.close(index);
            }
        }
    }
}

/// The full path, what state the file is in, and save and revert.
fn document_header(ui: &mut Ui, palette: &Palette, document: &mut Document) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let dirty = document.dirty();
            if !document.read_only {
                let shortcut = ui.ctx().format_shortcut(&SAVE);
                if ui
                    .add_enabled(dirty, egui::Button::new("Save"))
                    .on_hover_text(format!("Save ({shortcut})"))
                    .clicked()
                {
                    document.save();
                }
            }
            if ui
                .add_enabled(dirty || document.conflict, egui::Button::new("Revert"))
                .on_hover_text("Discard changes and read the file again")
                .clicked()
            {
                document.reload();
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let path = RichText::new(document.path.display().to_string())
                    .color(palette.text_secondary);
                ui.add(Label::new(path).truncate());
            });
        });
    });
    if document.read_only {
        ui.label(
            RichText::new("Read only: the file is too large to edit here")
                .color(palette.text_secondary),
        );
    }
    if document.conflict {
        ui.label(
            RichText::new(
                "The file changed on disk. Save to overwrite it, or Revert to take the new version.",
            )
            .color(palette.warning),
        );
    }
    if let Some(error) = &document.error {
        ui.label(RichText::new(error).color(palette.critical));
    }
}

/// Line numbers beside the text, scrolling together. Lines do not wrap.
fn body(ui: &mut Ui, palette: &Palette, document: &mut Document) {
    let font = FontId::monospace(12.5);
    let lines = document.text.lines().count().max(1)
        + usize::from(document.text.ends_with('\n'));
    let digits = lines.to_string().len();
    let numbers: String = (1..=lines)
        .map(|line| format!("{line:>digits$}\n"))
        .collect();
    let text_color = palette.text;
    let text_font = font.clone();
    let mut layouter = move |ui: &Ui, text: &dyn TextBuffer, _wrap_width: f32| -> Arc<Galley> {
        let job = LayoutJob::simple(
            text.as_str().to_owned(),
            text_font.clone(),
            text_color,
            f32::INFINITY,
        );
        ui.fonts_mut(|fonts| fonts.layout_job(job))
    };

    egui::ScrollArea::both()
        .id_salt(("editor_body", &document.path))
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.add(
                    Label::new(
                        RichText::new(numbers.trim_end_matches('\n'))
                            .font(font.clone())
                            .color(palette.text_secondary),
                    )
                    .selectable(false)
                    .extend(),
                );
                let mut text_edit = egui::TextEdit::multiline(&mut document.text)
                    .id_salt(("editor_text", &document.path))
                    .font(font.clone())
                    .code_editor()
                    .frame(egui::Frame::NONE)
                    .margin(egui::Margin::ZERO)
                    .desired_width(f32::INFINITY)
                    .desired_rows(lines)
                    .lock_focus(true)
                    .layouter(&mut layouter);
                if document.read_only {
                    text_edit = text_edit.interactive(false);
                }
                ui.add(text_edit);
            });
        });
}
