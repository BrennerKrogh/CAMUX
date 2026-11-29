//! Local codebase dependencies drawn as an orbitable map.

mod changes;
mod chat;
mod data_objects;
mod external;
mod imports;
mod layout;
mod links;
mod project;
mod scene;
mod summaries;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui::{self, Align, Layout, Pos2, Rect, RichText, vec2};

use crate::inkling::Inkling;
use crate::theme::Palette;
use crate::workspace::Workspace;

use changes::Changes;
use chat::Chat;
use links::{Links, Note};
use project::{ChangedFiles, Kind, Node, Project, Reference, View, quantity};
use scene::{Interaction, Scene};
use summaries::Summaries;

#[derive(Default)]
pub struct CodeMap {
    inkling: Option<Inkling>,
    path: String,
    current: Option<LoadedMap>,
    scan: Option<Receiver<Result<LoadedMap, String>>>,
    error: Option<String>,
    changes: Changes,
    session_root: Option<PathBuf>,
}

struct LoadedMap {
    project: Project,
    summaries: Option<Summaries>,
    /// The model's descriptions of the connections in the current view.
    links: Option<Links>,
    chat: Chat,
    views: Vec<View>,
    scene: Scene,
    selected: Option<Selection>,
    selected_import: usize,
    details_on_top: bool,
    source: Option<Result<String, String>>,
    change_paths: Vec<PathBuf>,
    changed_files: ChangedFiles,
    /// A file the user asked to edit, waiting to be handed to the editor.
    edit: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Node(usize),
    Edge(usize),
    /// A file's data object, or its overflow tab when the index is absent.
    DataObject(usize, Option<usize>),
}

impl Selection {
    fn node(self) -> Option<usize> {
        match self {
            Self::Node(id) | Self::DataObject(id, _) => Some(id),
            Self::Edge(_) => None,
        }
    }
}

impl LoadedMap {
    fn new(project: Project) -> Self {
        let overview = project.overview();
        Self {
            project,
            summaries: None,
            links: None,
            chat: Chat::default(),
            scene: Scene::new(&overview),
            views: vec![overview],
            selected: None,
            selected_import: 0,
            details_on_top: false,
            source: None,
            change_paths: Vec::new(),
            changed_files: ChangedFiles::default(),
            edit: None,
        }
    }

    fn set_changes(&mut self, paths: Vec<PathBuf>) {
        if paths != self.change_paths {
            self.changed_files = self.project.match_changed_paths(&paths);
            self.change_paths = paths;
        }
    }

    fn select(&mut self, selection: Option<Selection>) {
        if self.selected == selection {
            return;
        }
        self.selected = selection;
        self.selected_import = 0;
        self.load_source();
        if let Some(links) = &mut self.links {
            let view = self.views.last().unwrap();
            match selection {
                Some(Selection::Edge(id)) => links.select(&self.project, view, id),
                Some(Selection::Node(id)) if view.service(id).is_some() => {
                    links.select_service(&self.project, view, id);
                }
                _ => {}
            }
        }
    }

    fn load_source(&mut self) {
        let view = self.views.last().unwrap();
        let file = match self.selected {
            Some(Selection::Node(id)) => match view.nodes[id].kind {
                Kind::File(file) => Some(file),
                _ => None,
            },
            Some(Selection::Edge(id)) => {
                Some(view.edges[id].references[self.selected_import].source)
            }
            Some(Selection::DataObject(_, _)) | None => None,
        };
        self.source = file.map(|id| self.project.source(id).map_err(|error| error.to_string()));
    }

    fn begin_view(&mut self) {
        self.select(None);
        self.chat.clear();
        self.scene = Scene::new(self.views.last().unwrap());
        self.prioritize_summaries();
        if let Some(links) = &mut self.links {
            links.begin_view(&self.project, self.views.last().unwrap());
        }
    }

    fn prioritize_summaries(&self) {
        if let Some(summaries) = &self.summaries {
            let files =
                self.views
                    .last()
                    .unwrap()
                    .nodes
                    .iter()
                    .filter_map(|node| match node.kind {
                        Kind::File(id) => Some(id),
                        _ => None,
                    });
            summaries.prioritize(files.collect());
        }
    }

    /// Enters a folder or asks for a file to be opened in the editor.
    /// Returns true if the view changed.
    fn open_node(&mut self, id: usize) -> bool {
        let view = self.views.last().unwrap();
        let node = &view.nodes[id];
        if let Kind::File(file) = node.kind {
            self.edit = Some(self.project.root.join(self.project.file_path(file)));
            return false;
        }
        if matches!(node.kind, Kind::External(_)) {
            return false;
        }
        let scope = node.scope.clone();
        if let Some(parent) = node.parent {
            self.views
                .push(self.project.view(view.nodes[parent].scope.clone()));
        }
        self.views.push(self.project.view(scope));
        self.begin_view();
        true
    }

    fn navigation(&mut self, ui: &mut egui::Ui, scanning: bool) -> Option<PathBuf> {
        let palette = Palette::for_ui(ui);
        let parent = self.project.root.parent().map(Path::to_path_buf);
        let mut scan_parent = None;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !scanning && (self.views.len() > 1 || parent.is_some()),
                    egui::Button::new("Up"),
                )
                .on_hover_text("Go up one directory")
                .clicked()
            {
                if self.views.len() > 1 {
                    self.views.pop();
                    self.begin_view();
                } else {
                    scan_parent = parent;
                }
            }
            let mut navigate = None;
            for (index, view) in self.views.iter().enumerate().skip(1) {
                if index > 1 {
                    ui.label(RichText::new("/").color(palette.text_secondary));
                }
                if ui
                    .selectable_label(index + 1 == self.views.len(), &view.scope.name)
                    .clicked()
                {
                    navigate = Some(index + 1);
                }
            }
            if let Some(depth) = navigate
                && depth < self.views.len()
            {
                self.views.truncate(depth);
                self.begin_view();
            }
            let view = self.views.last().unwrap();
            if view.pages > 1 {
                let previous = ui
                    .add_enabled(view.page > 0, egui::Button::new("Previous page"))
                    .clicked();
                ui.label(format!("{} / {}", view.page + 1, view.pages));
                let next = ui
                    .add_enabled(view.page + 1 < view.pages, egui::Button::new("Next page"))
                    .clicked();
                if previous || next {
                    let page = if next { view.page + 1 } else { view.page - 1 };
                    let current = self.project.view_page(view.scope.clone(), page);
                    *self.views.last_mut().unwrap() = current;
                    self.begin_view();
                }
            }
        });
        ui.separator();
        scan_parent
    }

    /// Returns whether a click on the canvas cleared the current focus.
    fn ui(&mut self, ui: &mut egui::Ui) -> bool {
        let mut services_changed = false;
        let mut touched = Vec::new();
        if let Some(summaries) = &self.summaries {
            for (id, summary, detected) in summaries.take_updates() {
                touched.push(id);
                services_changed |= self.project.apply_summary(id, summary, detected);
            }
        }
        if let Some(Selection::DataObject(id, _)) = self.selected
            && let Kind::File(file) = self.views.last().unwrap().nodes[id].kind
            && touched.contains(&file)
        {
            self.select(None);
        }
        // An edit may have added or removed an import.
        if !touched.is_empty() && self.project.refresh_imports(&touched) {
            self.rebuild_connections();
        }
        if let Some(links) = &mut self.links {
            // A changed file may have changed what its connections do.
            if !touched.is_empty() {
                links.files_changed(&self.project, self.views.last().unwrap(), &touched);
            }
            links.take_updates();
        }
        if services_changed {
            self.refresh_services();
        }
        let view = self.views.last().unwrap();
        if view.nodes.is_empty() {
            ui.label("No supported source files were found in this folder.");
            return false;
        }
        let mut select = None;
        let mut open = None;
        let mut service_choice = None;
        ui.horizontal_wrapped(|ui| {
            for (id, node) in view.nodes[..view.group_count].iter().enumerate() {
                let selection = Selection::Node(id);
                let button =
                    ui.selectable_label(self.selected == Some(selection), &node.scope.name);
                if self.selected == Some(selection)
                    && (button.double_clicked() || button.triple_clicked())
                {
                    open = Some(id);
                } else if button.clicked() {
                    select = Some(selection);
                }
            }
            if !view.edges.is_empty() {
                ui.menu_button("Connections", |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .show(ui, |ui| {
                            for id in 0..view.edges.len() {
                                let caption =
                                    format!("{} · {}", view.edge_caption(id), view.edge_count(id),);
                                if ui.button(caption).clicked() {
                                    select = Some(Selection::Edge(id));
                                    ui.close();
                                }
                            }
                        });
                });
            }
            if !view.services.is_empty() {
                ui.menu_button("External services", |ui| {
                    let height = ui.spacing().interact_size.y;
                    egui::ScrollArea::vertical().max_height(300.0).show_rows(
                        ui,
                        height,
                        view.services.len(),
                        |ui, range| {
                            for service in &view.services[range] {
                                let caption = format!(
                                    "{} · {}",
                                    service.name,
                                    quantity(service.files, "file", "files")
                                );
                                if ui
                                    .button(caption)
                                    .on_hover_text(external::label(service.kind))
                                    .clicked()
                                {
                                    service_choice = Some(service.key.clone());
                                    ui.close();
                                }
                            }
                        },
                    );
                });
            }
        });

        if let Some(key) = service_choice {
            if self.views.last().unwrap().service_node(&key).is_none() {
                self.select(None);
                self.views.last_mut().unwrap().pinned_service = Some(key.clone());
                self.refresh_services();
            }
            select = self
                .views
                .last()
                .unwrap()
                .service_node(&key)
                .map(Selection::Node);
        }
        let view = self.views.last().unwrap();
        let (_, available) = ui.allocate_space(ui.available_size());
        let chat_top = available.bottom() - self.chat.height(available.height().max(0.0));
        let rect = Rect::from_min_max(available.min, egui::pos2(available.right(), chat_top));
        let chat_rect = Rect::from_min_max(egui::pos2(available.left(), chat_top), available.max);
        let cover = self
            .selected
            .map(|_| details_rect(rect, self.details_on_top));
        let mut chat_ui = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("code_map_chat")
                .max_rect(chat_rect),
        );
        chat_ui.set_clip_rect(ui.clip_rect().intersect(chat_rect));
        match self.chat.ui(&mut chat_ui, view) {
            Some(chat::Command::Search(question)) => {
                let cards = self
                    .scene
                    .visible_cards(rect, rect.intersect(ui.clip_rect()), cover);
                self.chat.start(ui, &self.project, view, &cards, question);
                ui.ctx().request_repaint();
            }
            Some(chat::Command::Select(id)) => select = Some(Selection::Node(id)),
            None => {}
        }
        let highlights = self.chat.highlights(view);

        // Worked out from the fields directly: the scene is borrowed below.
        let service_note = match (self.selected, &self.links) {
            (Some(Selection::Node(id)), Some(links)) => view
                .service(id)
                .and_then(|service| links.service_note(&service.key)),
            _ => None,
        };
        let clicked = self.scene.show(
            ui,
            &self.project,
            view,
            self.selected,
            &self.changed_files,
            highlights.as_deref(),
            self.links.as_ref().map_or(&[], Links::notes),
            service_note,
            rect,
            cover,
        );
        let mut focus_pointer = None;
        if let Some(Interaction::Select {
            selection,
            open: enter,
            pointer,
        }) = clicked
        {
            if enter
                && self.selected == Some(selection)
                && let Selection::Node(id) = selection
            {
                open = Some(id);
            } else {
                select = Some(selection);
                focus_pointer = Some(pointer);
                self.details_on_top = pointer.y >= rect.center().y;
            }
        } else if matches!(clicked, Some(Interaction::Deselect)) {
            self.select(None);
            self.chat.clear();
            self.set_changes(Vec::new());
            ui.ctx().request_repaint();
            return true;
        } else if select.is_some() {
            self.details_on_top = false;
        }
        if let Some(id) = open {
            if self.open_node(id) {
                ui.ctx().request_repaint();
                return false;
            }
            select = Some(Selection::Node(id));
        }
        if let Some(selection) = select {
            if let Selection::Node(id) = selection
                && !self.views.last().unwrap().nodes[id].children.is_empty()
            {
                self.scene.focus_folder(
                    id,
                    rect,
                    details_rect(rect, self.details_on_top),
                    ui.input(|input| input.time),
                    focus_pointer,
                );
            }
            self.select(Some(selection));
            ui.ctx().request_repaint();
        }

        if let Some(selection) = self.selected
            && ui.is_enabled()
            && rect.width() > 100.0
            && rect.height() > 100.0
        {
            self.details(ui, rect, selection);
        }
        false
    }

    /// Redraws the connections after the imports changed. The files and
    /// folders are the same, so the layout and the camera stay as they are.
    fn rebuild_connections(&mut self) {
        // Connections are numbered afresh; a selected one may not be the same.
        if matches!(self.selected, Some(Selection::Edge(_))) {
            self.select(None);
        }
        for view in &mut self.views {
            let pinned = view.pinned_service.take();
            let mut fresh = self.project.view_page(view.scope.clone(), view.page);
            if fresh.nodes.len() != view.nodes.len() {
                // Not the same boxes after all; leave this view alone.
                view.pinned_service = pinned;
                continue;
            }
            fresh.pinned_service = pinned;
            self.project.attach_services(&mut fresh);
            *view = fresh;
        }
        self.scene.refresh_services(self.views.last().unwrap());
        if let Some(links) = &mut self.links {
            links.begin_view(&self.project, self.views.last().unwrap());
        }
    }

    fn refresh_services(&mut self) {
        let view = self.views.last().unwrap();
        let service_selection = match self.selected {
            Some(Selection::Node(id)) => {
                view.service(id).map(|service| (service.key.clone(), None))
            }
            Some(Selection::Edge(id)) if id >= view.external_edge_start => {
                let edge = &view.edges[id];
                view.service(edge.to).map(|service| {
                    (
                        service.key.clone(),
                        Some((edge.from, edge.references[self.selected_import])),
                    )
                })
            }
            _ => None,
        };
        if let Some((key, _)) = &service_selection {
            self.views.last_mut().unwrap().pinned_service = Some(key.clone());
        }
        for view in &mut self.views {
            self.project.attach_services(view);
        }
        let view = self.views.last().unwrap();
        self.scene.refresh_services(view);
        // The services and their connections have been renumbered.
        if let Some(links) = &mut self.links {
            links.sync_services(&self.project, view);
        }
        if let Some((key, source)) = service_selection {
            self.selected = None;
            self.selected_import = 0;
            if let Some(node) = view.service_node(&key) {
                if let Some((from, reference)) = source {
                    if let Some((id, edge)) = view
                        .edges
                        .iter()
                        .enumerate()
                        .find(|(_, edge)| edge.from == from && edge.to == node)
                    {
                        self.selected = Some(Selection::Edge(id));
                        self.selected_import = edge
                            .references
                            .iter()
                            .position(|&entry: &Reference| entry == reference)
                            .unwrap_or(0);
                    }
                } else {
                    self.selected = Some(Selection::Node(node));
                }
            }
            self.load_source();
        }
    }

    fn details(&mut self, ui: &egui::Ui, viewer: Rect, selection: Selection) {
        let view = self.views.last().unwrap();
        let rect = details_rect(viewer, self.details_on_top);
        let mut close = false;
        let mut import_choice = None;
        let mut edit = None;
        let mut object_choice = None;
        egui::Area::new(egui::Id::unique("code_map_details"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .default_size(rect.size())
            .constrain_to(viewer)
            .sense(egui::Sense::click())
            .fade_in(false)
            .show(ui.ctx(), |ui| {
                ui.set_clip_rect(rect.intersect(viewer));
                let frame = egui::Frame::popup(ui.style()).inner_margin(9);
                frame.show(ui, |ui| {
                    let size = rect.size() - vec2(20.0, 20.0);
                    ui.set_min_size(size);
                    ui.set_max_size(size);
                    ui.horizontal(|ui| {
                        ui.strong(match selection {
                            Selection::Edge(id) if id >= view.external_edge_start => {
                                "Service references"
                            }
                            Selection::Edge(_) => "File-to-file imports",
                            Selection::DataObject(_, Some(_)) => "Data object",
                            Selection::DataObject(_, None) => "More data objects",
                            Selection::Node(id) => match view.nodes[id].kind {
                                Kind::File(_) => "Source file",
                                Kind::Folder => "Folder",
                                Kind::External(_) => "External service",
                            },
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            close = ui.small_button("Close details").clicked();
                        });
                    });
                    ui.separator();
                    match selection {
                        Selection::Node(id) if view.service(id).is_some() => {
                            self.service_details(ui, view, id)
                        }
                        Selection::Node(id) => {
                            self.node_details(ui, &view.nodes[id], &mut edit);
                        }
                        Selection::Edge(id) => import_choice = self.import_details(ui, view, id),
                        Selection::DataObject(id, index) => {
                            let node = &view.nodes[id];
                            let objects = self.project.data_objects(node);
                            egui::ScrollArea::vertical()
                                .max_height(ui.available_height())
                                .show(ui, |ui| {
                                    if let Some(index) = index {
                                        if let Some(object) = objects.get(index) {
                                            ui.strong(&object.name);
                                            ui.label(&object.description);
                                            ui.weak(format!("{}:{}", node.scope.name, object.line));
                                        }
                                    } else {
                                        for (index, object) in objects
                                            .iter()
                                            .enumerate()
                                            .skip(data_objects::VISIBLE_TABS)
                                        {
                                            if ui.link(&object.name).clicked() {
                                                object_choice =
                                                    Some(Selection::DataObject(id, Some(index)));
                                            }
                                            ui.label(&object.description);
                                            ui.add_space(3.0);
                                        }
                                    }
                                });
                        }
                    }
                });
            });

        if edit.is_some() {
            self.edit = edit;
        }
        if close {
            self.select(None);
            ui.ctx().request_repaint();
        } else if let Some(selection) = object_choice {
            self.select(Some(selection));
            ui.ctx().request_repaint();
        } else if let Some(index) = import_choice
            && self.selected_import != index
        {
            self.selected_import = index;
            self.load_source();
        }
    }

    /// What the selected outside service is used for, if one is selected
    /// and the model has been asked.
    fn service_note(&self, view: &View) -> Option<&Note> {
        let Some(Selection::Node(id)) = self.selected else {
            return None;
        };
        self.links.as_ref()?.service_note(&view.service(id)?.key)
    }

    fn service_details(&self, ui: &mut egui::Ui, view: &View, id: usize) {
        let service = view.service(id).unwrap();
        ui.heading(&service.name);
        if let Some(Note::Ready(text, _)) = self.service_note(view) {
            ui.label(text);
        }
        ui.label(format!(
            "{} · {}",
            external::label(service.kind),
            quantity(service.files, "connected file", "connected files")
        ));
        ui.separator();
        let mut references: Vec<_> = view.edges[view.external_edge_start..]
            .iter()
            .filter(|edge| edge.to == id)
            .flat_map(|edge| &edge.references)
            .copied()
            .collect();
        references.sort_unstable();
        let row_height = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical()
            .id_salt(("service_files", &service.key))
            .show_rows(ui, row_height, references.len(), |ui, range| {
                for reference in &references[range] {
                    let path = self.project.file_path(reference.source).display();
                    let text = format!("{path}:{}", reference.line);
                    ui.add(egui::Label::new(RichText::new(&text).monospace()).truncate())
                        .on_hover_text(text);
                }
            });
    }

    fn node_details(&self, ui: &mut egui::Ui, node: &Node, edit: &mut Option<PathBuf>) {
        let palette = Palette::for_ui(ui);
        ui.horizontal(|ui| {
            ui.heading(&node.scope.name);
            if let Kind::File(file) = node.kind {
                if ui.small_button("Copy file path").clicked() {
                    let path = self.project.root.join(&node.scope.directory);
                    ui.ctx().copy_text(path.display().to_string());
                }
                if ui.small_button("Open in editor").clicked() {
                    *edit = Some(self.project.root.join(self.project.file_path(file)));
                }
            }
        });
        ui.add(
            egui::Label::new(
                RichText::new(node.scope.directory.display().to_string())
                    .color(palette.text_secondary),
            )
            .truncate(),
        );
        if let Some(summary) = self.project.file_summary(node) {
            ui.label(&summary.detail);
        } else if !node.summary.is_empty() {
            ui.label(&node.summary);
        }
        ui.label(&node.fallback);

        let dependencies = self.project.targets(node);
        if let Some(source) = &self.source {
            ui.separator();
            ui.horizontal(|ui| {
                ui.strong("Source");
                if !dependencies.is_empty() {
                    ui.menu_button(
                        quantity(dependencies.len(), "local dependency", "local dependencies"),
                        |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    for path in &dependencies {
                                        ui.label(
                                            RichText::new(path.display().to_string()).monospace(),
                                        );
                                    }
                                });
                        },
                    );
                }
            });
            match source {
                Ok(contents) => source_preview(ui, &node.scope.directory, contents),
                Err(error) => {
                    ui.label(error);
                }
            }
        } else if !dependencies.is_empty() {
            ui.separator();
            ui.strong(quantity(
                dependencies.len(),
                "local dependency",
                "local dependencies",
            ));
            egui::ScrollArea::vertical()
                .id_salt(("code_map_dependencies", &node.scope.directory))
                .show(ui, |ui| {
                    for path in dependencies {
                        ui.label(RichText::new(path.display().to_string()).monospace());
                    }
                });
        }
    }

    fn import_details(&self, ui: &mut egui::Ui, view: &View, id: usize) -> Option<usize> {
        let edge = &view.edges[id];
        let caption = view.edge_caption(id);
        ui.add(egui::Label::new(RichText::new(&caption).heading()).truncate())
            .on_hover_text(caption);
        if let Some(Note::Ready(text, importance)) =
            self.links.as_ref().and_then(|links| links.notes().get(id))
        {
            ui.label(text);
            if let Some(level) = importance {
                ui.label(
                    RichText::new(format!("Importance {level} of 4"))
                        .small()
                        .color(Palette::for_ui(ui).text_secondary),
                );
            }
        }
        let import = edge.references[self.selected_import];
        if let Some(Ok(contents)) = &self.source
            && let Some(line) = import
                .line
                .checked_sub(1)
                .and_then(|index| contents.lines().nth(index))
        {
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{}  {}", import.line, line.trim())).monospace(),
                )
                .truncate(),
            )
            .on_hover_text(line);
        }
        ui.separator();
        let mut choice = None;
        let row_height = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical()
            .id_salt((
                "code_map_file_imports",
                &view.scope.directory,
                edge.from,
                edge.to,
            ))
            .show_rows(ui, row_height, edge.count(), |ui, range| {
                for index in range {
                    let text = self
                        .project
                        .reference_label(edge.references[index], &view.nodes[edge.to].scope.name);
                    if ui
                        .add(
                            egui::Button::selectable(
                                self.selected_import == index,
                                RichText::new(&text).monospace(),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&text)
                        .clicked()
                    {
                        choice = Some(index);
                    }
                }
            });
        choice
    }
}

fn details_rect(viewer: Rect, on_top: bool) -> Rect {
    let available = viewer.shrink(6.0);
    let width = available.width().min(470.0);
    let height = (available.height() * 0.44).min(260.0);
    let top = if on_top {
        available.top()
    } else {
        available.bottom() - height
    };
    Rect::from_min_size(
        Pos2::new(available.right() - width, top),
        vec2(width, height),
    )
}

fn source_preview(ui: &mut egui::Ui, path: &Path, contents: &str) {
    let lines: Vec<_> = contents.lines().collect();
    let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
    egui::ScrollArea::both()
        .id_salt(("code_map_source", path))
        .auto_shrink(false)
        .show_rows(ui, row_height, lines.len(), |ui, range| {
            for index in range {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{:>4}  {}", index + 1, lines[index])).monospace(),
                    )
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
            }
        });
}

impl CodeMap {
    pub fn new(inkling: Option<Inkling>) -> Self {
        Self {
            inkling,
            ..Self::default()
        }
    }

    /// A file the user double-clicked or chose to edit, once.
    pub fn take_edit_request(&mut self) -> Option<PathBuf> {
        self.current.as_mut()?.edit.take()
    }

    pub fn open(&mut self, ctx: &egui::Context, workspace: &Workspace) {
        if self.current.is_none() && self.path.is_empty() {
            self.use_active_pane(ctx, workspace);
        }
    }

    fn use_active_pane(&mut self, ctx: &egui::Context, workspace: &Workspace) {
        let Some(path) = workspace.active_directory() else {
            self.error = Some("Choose a project folder or open a terminal in that project.".into());
            return;
        };
        self.path = path.display().to_string();
        if std::env::home_dir().as_deref() == Some(path.as_path()) {
            self.error =
                Some("Enter a project folder or change directories in the active terminal.".into());
        } else {
            self.start_scan(ctx, path, true);
        }
    }

    fn browse_folder(&mut self, ctx: &egui::Context, folder: PathBuf) {
        self.changes.clear();
        self.session_root = None;
        self.path = folder.display().to_string();
        self.start_scan(ctx, folder, false);
    }

    fn start_scan(&mut self, ctx: &egui::Context, path: PathBuf, from_pane: bool) {
        self.error = None;
        let (send, receive) = mpsc::channel();
        self.scan = Some(receive);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = Project::scan(&path, from_pane).map(LoadedMap::new);
            let _ = send.send(result);
            ctx.request_repaint();
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, workspace: &Workspace) {
        if let Some(scan) = &self.scan {
            let result = match scan.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => {
                    Some(Err("The project scan stopped unexpectedly.".into()))
                }
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.scan = None;
                match result {
                    Ok(mut map) => {
                        if let Some(inkling) = &self.inkling {
                            map.chat.model = Some(inkling.clone());
                            map.summaries = Some(Summaries::watch(&map.project, inkling, ui.ctx()));
                            map.prioritize_summaries();
                            let mut links = Links::start(&map.project, inkling, ui.ctx());
                            links.begin_view(&map.project, map.views.last().unwrap());
                            map.links = Some(links);
                        }
                        self.path = map.project.root.display().to_string();
                        self.current = Some(map);
                    }
                    Err(error) => self.error = Some(error),
                }
            }
        }

        let palette = Palette::for_ui(ui);
        let mut scan = false;
        let mut use_pane = false;
        ui.heading("Code Map");
        let root = self.current.as_ref().map(|map| map.project.root.as_path());
        let file_changes = self.changes.ui(ui, workspace, root);
        let new_root = file_changes
            .as_ref()
            .and_then(|changes| changes.session_root.as_ref());
        if self.scan.is_none() && new_root != self.session_root.as_ref() {
            self.session_root = new_root.cloned();
            if let Some(folder) = new_root
                && root.is_none_or(|root| !folder.starts_with(root))
            {
                self.path = folder.display().to_string();
                self.start_scan(ui.ctx(), folder.clone(), true);
            }
        }
        if let Some(map) = &mut self.current {
            map.set_changes(file_changes.map_or_else(Vec::new, |changes| changes.paths));
        }

        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(self.scan.is_none(), |ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.path)
                        .desired_width((ui.available_width() - 210.0).clamp(130.0, 580.0))
                        .hint_text("/path/to/project")
                        .id_salt("code_map_folder"),
                );
                scan = (field.lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter)))
                    || ui.button("Scan folder").clicked();
                use_pane = ui.button("Use active pane").clicked();
            });
        });
        if use_pane {
            self.changes.clear();
            self.session_root = None;
            self.use_active_pane(ui.ctx(), workspace);
        } else if scan && !self.path.trim().is_empty() {
            let value = self.path.trim();
            let folder = value
                .strip_prefix("~/")
                .and_then(|rest| std::env::home_dir().map(|home| home.join(rest)))
                .unwrap_or_else(|| PathBuf::from(value));
            self.browse_folder(ui.ctx(), folder);
        }

        if self.scan.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Scanning project…");
            });
        } else if let Some(error) = &self.error {
            ui.label(RichText::new(error).color(palette.text_secondary));
        } else if self.current.as_ref().is_some_and(|map| map.project.limited) {
            ui.label(
                RichText::new(
                    "Showing the first 24,000 source files. Scan a subfolder to narrow the map.",
                )
                .color(palette.text_secondary),
            );
        }
        ui.separator();
        if let Some(map) = &mut self.current {
            let parent = map.navigation(ui, self.scan.is_some());
            if map.ui(ui) {
                self.changes.clear();
                self.session_root = None;
            }
            if let Some(parent) = parent {
                self.browse_folder(ui.ctx(), parent);
            }
        } else if self.scan.is_none() {
            ui.label("Choose a project folder to explore its modules and local dependencies.");
            ui.label(RichText::new("Import edges are available for Rust and relative JavaScript and TypeScript imports.")
                .color(palette.text_secondary));
        }
    }
}
