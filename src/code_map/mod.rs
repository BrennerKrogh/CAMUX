//! Local codebase dependencies drawn as an orbitable map.

mod imports;
mod layout;
mod project;
mod scene;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui::{self, Align, Layout, Pos2, Rect, RichText, vec2};

use crate::theme::Palette;
use crate::workspace::Workspace;

use project::{Edge, Kind, Node, Project, View, quantity};
use scene::Scene;

#[derive(Default)]
pub struct CodeMap {
    path: String,
    current: Option<LoadedMap>,
    scan: Option<Receiver<Result<LoadedMap, String>>>,
    error: Option<String>,
    /// The session folder the map was last pointed at, and whose it was.
    shown: Option<PathBuf>,
    shown_pane: Option<u32>,
    /// The user picked what to show, so the map stops following the
    /// sessions until told to again.
    manual: bool,
}

struct LoadedMap {
    project: Project,
    views: Vec<View>,
    scene: Scene,
    selected: Option<Selection>,
    selected_import: usize,
    details_on_top: bool,
    source: Option<Result<String, String>>,
    /// A file the user asked to edit, waiting to be handed to the editor.
    edit: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Node(usize),
    Edge(usize),
}

impl LoadedMap {
    fn new(project: Project) -> Self {
        let overview = project.overview();
        Self {
            project,
            scene: Scene::new(&overview),
            views: vec![overview],
            selected: None,
            selected_import: 0,
            details_on_top: false,
            source: None,
            edit: None,
        }
    }

    fn select(&mut self, selection: Option<Selection>) {
        if self.selected == selection {
            return;
        }
        self.selected = selection;
        self.selected_import = 0;
        self.load_source();
    }

    fn load_source(&mut self) {
        let view = self.views.last().unwrap();
        let file = match self.selected {
            Some(Selection::Node(id)) => match view.nodes[id].kind {
                Kind::File(file) => Some(file),
                _ => None,
            },
            Some(Selection::Edge(id)) => Some(view.edges[id].imports[self.selected_import].source),
            None => None,
        };
        self.source = file.map(|id| self.project.source(id).map_err(|error| error.to_string()));
    }

    fn begin_view(&mut self) {
        self.select(None);
        self.scene = Scene::new(self.views.last().unwrap());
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
            if ui
                .selectable_label(self.views.len() == 1, "Overview")
                .clicked()
                && self.views.len() > 1
            {
                self.views.truncate(1);
                self.begin_view();
            }
            let mut navigate = None;
            for (index, view) in self.views.iter().enumerate().skip(1) {
                ui.label(RichText::new("/").color(palette.text_secondary));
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
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("Reset view").clicked() {
                    self.scene.reset();
                }
                ui.label(
                    RichText::new("Double-click a folder to enter it, a file to edit it")
                        .color(palette.text_secondary),
                );
            });
        });
        ui.separator();
        scan_parent
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let view = self.views.last().unwrap();
        if view.nodes.is_empty() {
            ui.label("No supported source files were found in this folder.");
            return;
        }
        let mut select = None;
        let mut open = None;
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
                            for (id, edge) in view.edges.iter().enumerate() {
                                let caption = format!(
                                    "{} → {} · {}",
                                    view.node_label(edge.from),
                                    view.node_label(edge.to),
                                    quantity(edge.count(), "import", "imports"),
                                );
                                if ui.button(caption).clicked() {
                                    select = Some(Selection::Edge(id));
                                    ui.close();
                                }
                            }
                        });
                });
            }
        });

        let (_, rect) = ui.allocate_space(ui.available_size());
        let cover = self
            .selected
            .map(|_| details_rect(rect, self.details_on_top));
        let clicked = self.scene.show(ui, view, self.selected, rect, cover);
        if let Some(hit) = clicked {
            if hit.open
                && self.selected == Some(hit.selection)
                && let Selection::Node(id) = hit.selection
            {
                open = Some(id);
            } else {
                select = Some(hit.selection);
                self.details_on_top = hit.pointer.y >= rect.center().y;
            }
        } else if select.is_some() {
            self.details_on_top = false;
        }
        if let Some(id) = open {
            if self.open_node(id) {
                ui.ctx().request_repaint();
                return;
            }
            select = Some(Selection::Node(id));
        }
        if let Some(selection) = select {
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
    }

    fn details(&mut self, ui: &egui::Ui, viewer: Rect, selection: Selection) {
        let view = self.views.last().unwrap();
        let rect = details_rect(viewer, self.details_on_top);
        let mut close = false;
        let mut import_choice = None;
        let mut edit = None;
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
                            Selection::Edge(_) => "File-to-file imports",
                            Selection::Node(id) => match view.nodes[id].kind {
                                Kind::File(_) => "Source file",
                                Kind::Folder => "Folder",
                            },
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            close = ui.small_button("Close details").clicked();
                        });
                    });
                    ui.separator();
                    match selection {
                        Selection::Node(id) => {
                            self.node_details(ui, &view.nodes[id], &mut edit);
                        }
                        Selection::Edge(id) => {
                            import_choice = self.import_details(ui, view, &view.edges[id])
                        }
                    }
                });
            });

        if edit.is_some() {
            self.edit = edit;
        }
        if close {
            self.select(None);
        } else if let Some(index) = import_choice
            && self.selected_import != index
        {
            self.selected_import = index;
            self.load_source();
        }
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
        if !node.summary.is_empty() {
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

    fn import_details(&self, ui: &mut egui::Ui, view: &View, edge: &Edge) -> Option<usize> {
        let caption = format!(
            "{} → {}",
            view.node_label(edge.from),
            view.node_label(edge.to)
        );
        ui.add(egui::Label::new(RichText::new(&caption).heading()).truncate())
            .on_hover_text(caption);
        let import = edge.imports[self.selected_import];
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
                    let entry = edge.imports[index];
                    let source = self.project.file_path(entry.source).display();
                    let target = self.project.file_path(entry.target).display();
                    let text = format!("{source}:{} → {target}", entry.line);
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
        self.manual = true;
        self.shown = None;
        self.shown_pane = None;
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

    /// One button per session, named for what the session is doing, and a
    /// switch for following whichever session moved most recently. Picking a
    /// session shows the folder it last worked in.
    fn session_selector(&mut self, ui: &mut egui::Ui, workspace: &Workspace) {
        let (areas, active) = workspace.work_areas();
        // A session sitting in the home folder has no project to map.
        let home = std::env::home_dir();
        let areas: Vec<_> = areas
            .into_iter()
            .filter(|area| Some(area.folder.as_path()) != home.as_deref())
            .collect();
        if areas.is_empty() {
            return;
        }

        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            let follow = ui
                .selectable_label(!self.manual, "Follow latest")
                .on_hover_text("Show the folder most recently worked on in any session");
            if follow.clicked() {
                self.manual = false;
            }
            for area in &areas {
                let selected = self.shown_pane == Some(area.pane)
                    && self.shown.as_deref() == Some(area.folder.as_path());
                // What the session is doing says which is which; the folder
                // alone does not when several share a project.
                let name = area.topic.clone().unwrap_or_else(|| area.header());
                let button = ui
                    .selectable_label(selected, name)
                    .on_hover_text(area.header());
                if button.clicked() {
                    self.manual = true;
                    chosen = Some((area.pane, area.folder.clone()));
                }
            }
        });

        if !self.manual && self.scan.is_none() {
            // The most recent move; between equals, the active session's.
            let latest = areas
                .iter()
                .max_by_key(|area| (area.since, area.pane == active));
            if let Some(latest) = latest {
                if self.shown.as_ref() != Some(&latest.folder) {
                    chosen = Some((latest.pane, latest.folder.clone()));
                } else {
                    // Same folder, possibly reached by a different session.
                    self.shown_pane = Some(latest.pane);
                }
            }
        }
        if let Some((pane, folder)) = chosen {
            let already_shown = self.shown.as_ref() == Some(&folder);
            self.shown_pane = Some(pane);
            if !already_shown {
                self.path = folder.display().to_string();
                self.shown = Some(folder.clone());
                self.start_scan(ui.ctx(), folder, false);
            }
        }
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
                    Ok(map) => {
                        self.path = map.project.root.display().to_string();
                        self.current = Some(map);
                    }
                    Err(error) => self.error = Some(error),
                }
            }
        }

        self.session_selector(ui, workspace);

        let palette = Palette::for_ui(ui);
        let mut scan = false;
        let mut use_pane = false;
        ui.heading("Code Map");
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
            self.manual = true;
            self.shown = None;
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
            map.ui(ui);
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
