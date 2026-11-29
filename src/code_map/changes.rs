//! Selects file changes from a terminal session or a GitHub pull request.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui::{self, Align, Layout, RichText};

use crate::github::{self, PullRequest};
use crate::theme::Palette;
use crate::workspace::{WorkArea, Workspace};

use super::project::git_root;

#[derive(Default)]
pub(super) struct Changes {
    target: Option<Target>,
    requests: Option<(PathBuf, Load<RepositoryRequests>)>,
    files: HashMap<PullRequest, Load<Vec<PathBuf>>>,
}

#[derive(Clone, PartialEq, Eq)]
enum Target {
    Latest,
    Session(u32),
    PullRequest { pr: PullRequest, checkout: PathBuf },
}

enum Load<T> {
    Loading(Receiver<Result<T, String>>),
    Ready(Result<T, String>),
}

impl<T: Send + 'static> Load<T> {
    fn start(
        ctx: &egui::Context,
        task: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Self {
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(task());
            ctx.request_repaint();
        });
        Self::Loading(receive)
    }

    fn poll(&mut self) {
        if let Self::Loading(receive) = self {
            *self = match receive.try_recv() {
                Ok(result) => Self::Ready(result),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    Self::Ready(Err("The GitHub lookup stopped.".to_owned()))
                }
            };
        }
    }
}

struct RepositoryRequests {
    checkout: PathBuf,
    repo: String,
    open: Result<Vec<(PullRequest, String)>, String>,
}

pub(super) struct ChangeSet {
    pub session_root: Option<PathBuf>,
    pub paths: Vec<PathBuf>,
}

impl Changes {
    pub fn clear(&mut self) {
        self.target = None;
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        workspace: &Workspace,
        root: Option<&Path>,
    ) -> Option<ChangeSet> {
        let (mut areas, active) = workspace.work_areas();
        let home = std::env::home_dir();
        areas.retain(|area| Some(area.root.as_path()) != home.as_deref());

        if let Some((_, requests)) = &mut self.requests {
            requests.poll();
        }
        for files in self.files.values_mut() {
            files.poll();
        }

        let mut selected = None;
        let mut refresh = false;
        let target = self.target.clone();
        let target = target.as_ref();
        ui.horizontal_wrapped(|ui| {
            hover_menu(ui, "Sessions", |ui| {
                if ui
                    .selectable_label(target == Some(&Target::Latest), "Follow latest")
                    .clicked()
                {
                    selected = Some(Target::Latest);
                    ui.close();
                }
                if areas.is_empty() {
                    ui.label("No sessions with a project");
                }
                egui::ScrollArea::vertical()
                    .max_height(275.0)
                    .show(ui, |ui| {
                        for area in &areas {
                            let option = Target::Session(area.pane);
                            let name = area.topic.clone().unwrap_or_else(|| area.header());
                            let title = format!(
                                "{name} · {}",
                                super::quantity(area.files.len(), "edit", "edits")
                            );
                            if ui
                                .selectable_label(target == Some(&option), title)
                                .clicked()
                            {
                                selected = Some(option);
                                ui.close();
                            }
                        }
                    });
            });
            let pr_menu = hover_menu(ui, "Pull requests", |ui| {
                match self
                    .requests
                    .as_ref()
                    .filter(|(path, _)| Some(path.as_path()) == root)
                {
                    Some((_, Load::Ready(Ok(requests)))) => {
                        refresh = ui.small_button("Refresh pull requests").clicked();
                        let mut options = BTreeMap::new();
                        for session in workspace.github_sessions() {
                            for pr in session
                                .pull_requests
                                .into_iter()
                                .filter(|pr| pr.repository() == requests.repo)
                            {
                                options.entry(pr.number).or_insert((pr, String::new()));
                            }
                        }
                        if let Ok(open) = &requests.open {
                            options.extend(
                                open.iter()
                                    .map(|(pr, title)| (pr.number, (pr.clone(), title.clone()))),
                            );
                        }
                        if options.is_empty() {
                            ui.label("No open or session-linked pull requests");
                        }
                        if let Err(error) = &requests.open {
                            ui.label(error);
                        }
                        egui::ScrollArea::vertical()
                            .max_height(300.0)
                            .show(ui, |ui| {
                                for (pr, title) in options.into_values().rev() {
                                    let name = if title.is_empty() {
                                        format!("{} #{}", requests.repo, pr.number)
                                    } else {
                                        format!("#{} · {title}", pr.number)
                                    };
                                    let option = Target::PullRequest {
                                        pr,
                                        checkout: requests.checkout.clone(),
                                    };
                                    if ui.selectable_label(target == Some(&option), name).clicked()
                                    {
                                        selected = Some(option);
                                        ui.close();
                                    }
                                }
                            });
                    }
                    Some((_, Load::Ready(Err(error)))) => {
                        ui.label(error);
                        refresh = ui.small_button("Retry lookup").clicked();
                    }
                    _ if root.is_none() => {
                        ui.label("Open a project to find its pull requests");
                    }
                    _ => {
                        ui.label("Looking up pull requests…");
                    }
                }
            });
            if let Some(root) = root
                && pr_menu
                && (refresh || self.requests.as_ref().is_none_or(|(path, _)| path != root))
            {
                let path = root.to_path_buf();
                let checkout = path.clone();
                self.requests = Some((
                    path,
                    Load::start(ui.ctx(), move || {
                        let checkout = git_root(&checkout).unwrap_or(checkout);
                        let repo = github::checkout_repository(&checkout)
                            .ok_or("No GitHub remote found for this project.")?;
                        let open = github::open_pull_requests(&repo);
                        Ok(RepositoryRequests {
                            checkout,
                            repo,
                            open,
                        })
                    }),
                ));
            }
            if let Some(choice) = selected {
                if let Target::PullRequest { pr, .. } = &choice {
                    if !matches!(self.files.get(pr), Some(Load::Loading(_))) {
                        let lookup = pr.clone();
                        self.files.insert(
                            pr.clone(),
                            Load::start(ui.ctx(), move || github::changed_paths(&lookup)),
                        );
                    }
                }
                self.target = Some(choice);
            }
            if self.target.is_some() && ui.small_button("Clear changes").clicked() {
                self.clear();
            }
        });

        let target = self.target.as_ref()?;
        let (caption, session_root, mut paths) = match target {
            Target::Latest | Target::Session(_) => {
                let area: Option<&WorkArea> = match target {
                    Target::Latest => areas.iter().max_by_key(|area| {
                        (!area.files.is_empty(), area.since, area.pane == active)
                    }),
                    Target::Session(pane) => areas.iter().find(|area| area.pane == *pane),
                    _ => unreachable!(),
                };
                let Some(area) = area else {
                    ui.label("This session has no recorded edits.");
                    return None;
                };
                let mut name = area.topic.clone().unwrap_or_else(|| area.label.clone());
                if matches!(target, Target::Latest) {
                    name = format!("Latest · {name}");
                }
                (name, Some(area.root.clone()), area.files.clone())
            }
            Target::PullRequest { pr, checkout } => match self.files.get(pr) {
                Some(Load::Ready(Ok(paths))) => (
                    format!("{} #{}", pr.repository(), pr.number),
                    None,
                    paths.iter().map(|path| checkout.join(path)).collect(),
                ),
                Some(Load::Ready(Err(error))) => {
                    ui.label(error);
                    return None;
                }
                _ => {
                    ui.label("Loading pull request changes…");
                    return None;
                }
            },
        };
        paths.sort_unstable();
        paths.dedup();
        let palette = Palette::for_ui(ui);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(caption).color(palette.text_secondary));
            if paths.is_empty() {
                ui.label("No changed files recorded");
            } else {
                ui.menu_button(
                    super::quantity(paths.len(), "changed file", "changed files"),
                    |ui| {
                        let height = ui.spacing().interact_size.y;
                        egui::ScrollArea::vertical().max_height(300.0).show_rows(
                            ui,
                            height,
                            paths.len(),
                            |ui, range| {
                                for path in &paths[range] {
                                    let relative = root
                                        .and_then(|root| path.strip_prefix(root).ok())
                                        .unwrap_or(path);
                                    let name = relative.display().to_string();
                                    ui.add(
                                        egui::Label::new(RichText::new(&name).monospace())
                                            .truncate(),
                                    )
                                    .on_hover_text(name);
                                }
                            },
                        );
                    },
                );
            }
        });
        Some(ChangeSet {
            session_root,
            paths,
        })
    }
}

fn hover_menu(ui: &mut egui::Ui, label: &str, content: impl FnOnce(&mut egui::Ui)) -> bool {
    let button = ui.button(label);
    let id = egui::Popup::default_response_id(&button);
    if button.hovered() || button.clicked() {
        if !egui::Popup::is_id_open(ui.ctx(), id) {
            egui::Popup::open_id(ui.ctx(), id);
        }
    }
    let popup = egui::Popup::from_response(&button)
        .kind(egui::PopupKind::Menu)
        .open_memory(None)
        .layout(Layout::top_down_justified(Align::Min))
        .gap(0.0)
        .show(content);
    if let Some(popup) = popup {
        let hover = ui.input(|input| input.pointer.hover_pos());
        if hover.is_some_and(|pos| {
            !button
                .rect
                .union(popup.response.rect)
                .expand(3.0)
                .contains(pos)
        }) {
            egui::Popup::close_id(ui.ctx(), id);
        }
        true
    } else {
        false
    }
}
