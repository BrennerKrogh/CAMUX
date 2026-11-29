//! Questions about the cards currently in the Code Map viewport.

mod search;

use std::path::PathBuf;

use crate::inkling::Inkling;
use eframe::egui::{self, RichText};

use super::project::{Kind, Project, View};
use search::Request;

#[derive(Clone, PartialEq, Eq)]
enum Card {
    File(usize),
    Folder(PathBuf),
    Service(String),
}

impl Card {
    fn at(view: &View, id: usize) -> Self {
        match view.nodes[id].kind {
            Kind::File(file) => Self::File(file),
            Kind::Folder => Self::Folder(view.nodes[id].scope.directory.clone()),
            Kind::External(_) => Self::Service(view.service(id).unwrap().key.clone()),
        }
    }

    fn in_view(&self, view: &View) -> Option<usize> {
        match self {
            Self::File(file) => view
                .nodes
                .iter()
                .position(|node| node.kind == Kind::File(*file)),
            Self::Folder(path) => view.nodes[..view.external_node_start]
                .iter()
                .position(|node| node.kind == Kind::Folder && &node.scope.directory == path),
            Self::Service(key) => view.service_node(key),
        }
    }
}

pub(super) enum Command {
    Search(String),
    Select(usize),
}

#[derive(Default)]
pub(super) struct Chat {
    pub model: Option<Inkling>,
    open: bool,
    draft: String,
    request: Option<Request>,
}

impl Chat {
    pub fn height(&self, available: f32) -> f32 {
        if self.open {
            (available * 0.38).clamp(110.0, 216.0).min(available)
        } else {
            26.0_f32.min(available)
        }
    }

    pub fn clear(&mut self) {
        self.request = None;
    }

    pub fn start(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        view: &View,
        cards: &[usize],
        question: String,
    ) {
        self.request = Some(Request::start(
            ui.ctx(),
            self.model.as_ref(),
            project,
            view,
            cards,
            question,
        ));
    }

    pub fn highlights(&self, view: &View) -> Option<Vec<bool>> {
        let request = self.request.as_ref()?;
        let mut nodes = vec![false; view.nodes.len()];
        for result in &request.matches {
            if let Some(id) = result.card.in_view(view) {
                nodes[id] = true;
            }
        }
        nodes.iter().any(|&marked| marked).then_some(nodes)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, view: &View) -> Option<Command> {
        if let Some(request) = &mut self.request {
            request.poll();
        }
        let was_open = self.open;
        let mut clear = false;
        ui.horizontal(|ui| {
            let caption = if was_open {
                "▾  Ask Code Map"
            } else {
                "▴  Ask Code Map"
            };
            if ui.button(caption).clicked() {
                self.open = !was_open;
                ui.ctx().request_repaint();
            }
            if let Some(request) = &self.request {
                if request.total > 0 {
                    ui.label(format!(
                        "{} / {} jobs completed",
                        request.completed, request.total
                    ));
                }
                if was_open {
                    clear = ui
                        .small_button(if request.running() { "Cancel" } else { "Clear" })
                        .clicked();
                }
            }
        });
        if clear {
            if let Some(request) = &mut self.request
                && request.running()
            {
                request.cancel();
            } else {
                self.clear();
            }
            ui.ctx().request_repaint();
        }

        if !was_open {
            return None;
        }

        // The answer scrolls independently, keeping the composer at the bottom.
        let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y * 2.0;
        let height = (ui.available_height() - row).max(0.0);
        let mut action = None;
        if height > 0.0 {
            ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| {
                ui.set_min_height(height);
                if let Some(request) = &self.request {
                    egui::ScrollArea::vertical()
                        .id_salt("code_map_answer")
                        .max_height(height)
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            ui.label(RichText::new(&request.question).strong());
                            if request.matches.is_empty() {
                                if request.running() {
                                    ui.label("Checking the visible cards…");
                                } else if request.error.is_none() && !request.cancelled {
                                    ui.label("No matching cards in the searched view.");
                                }
                            } else {
                                ui.label(super::quantity(
                                    request.matches.len(),
                                    "matching card",
                                    "matching cards",
                                ));
                                for result in &request.matches {
                                    if let Some(id) = result.card.in_view(view) {
                                        let caption =
                                            format!("{} · {}", result.name, result.reason);
                                        let button = ui
                                            .add(egui::Button::selectable(false, &caption).wrap());
                                        let button = if let Some(citation) = &result.citation {
                                            button.on_hover_text(citation)
                                        } else {
                                            button
                                        };
                                        if button.clicked() {
                                            action = Some(Command::Select(id));
                                        }
                                    }
                                }
                            }
                            if request.cancelled {
                                ui.label("Search canceled.");
                            }
                            if let Some(error) = &request.error {
                                ui.label(error);
                            }
                        });
                }
            });
        }

        ui.horizontal(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.draft)
                    .id_salt("code_map_question")
                    .hint_text("What writes to a database?")
                    .char_limit(240)
                    .desired_width((ui.available_width() - 65.0).max(20.0)),
            );
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let valid = !self.draft.trim().is_empty();
            if (ui.add_enabled(valid, egui::Button::new("Send")).clicked() || enter) && valid {
                let question = std::mem::take(&mut self.draft).trim().to_owned();
                action = Some(Command::Search(question));
                field.request_focus();
            }
        });
        action
    }
}
