//! Session-linked pull requests and their details.

mod cli;
mod pull_request;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui::{self, Align, Button, Layout, RichText, ScrollArea, Ui};

use crate::theme::Palette;
use crate::workspace::{GitHubSession, SessionKey, Workspace, process_directory};

pub use cli::gh_executable;
pub use pull_request::PullRequest;

const MAX_DETAIL_REQUESTS: usize = 3;

#[derive(Default)]
pub struct GitHub {
    session: Option<SessionKey>,
    selected: Option<PullRequest>,
    titles: HashMap<PullRequest, String>,
    details: HashMap<PullRequest, DetailLoad>,
    scanned: Vec<SessionKey>,
    scan: Option<Receiver<BranchMatch>>,
    refresh: bool,
}

struct BranchMatch {
    session: SessionKey,
    pr: PullRequest,
    title: String,
}

enum DetailLoad {
    Loading(Receiver<Result<cli::Details, String>>),
    Loaded(cli::Details),
    Failed(String),
}

impl GitHub {
    pub fn refresh(&mut self) {
        self.refresh = true;
    }

    pub fn tick(&mut self, workspace: &mut Workspace) {
        if let Some(scan) = &self.scan {
            loop {
                match scan.try_recv() {
                    Ok(found) => {
                        self.titles.insert(found.pr.clone(), found.title);
                        workspace.link_pull_request(found.session, found.pr);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.scan = None;
                        break;
                    }
                }
            }
        }
        for (pr, state) in &mut self.details {
            let DetailLoad::Loading(recv) = state else {
                continue;
            };
            *state = match recv.try_recv() {
                Ok(Ok(details)) => {
                    self.titles.insert(pr.clone(), details.title.clone());
                    DetailLoad::Loaded(details)
                }
                Ok(Err(error)) => DetailLoad::Failed(error),
                Err(TryRecvError::Disconnected) => {
                    DetailLoad::Failed("The GitHub lookup stopped unexpectedly.".to_owned())
                }
                Err(TryRecvError::Empty) => continue,
            };
        }
    }

    fn scan_checkouts(&mut self, ctx: &egui::Context, sessions: &[GitHubSession]) {
        if self.scan.is_some() {
            return;
        }
        let targets: Vec<_> = sessions
            .iter()
            .filter_map(|session| Some((session.key, session.pid?)))
            .collect();
        let keys: Vec<_> = targets.iter().map(|&(key, _)| key).collect();
        if !self.refresh && self.scanned == keys {
            return;
        }
        self.refresh = false;
        self.scanned = keys;
        if targets.is_empty() {
            return;
        }
        let (send, recv) = mpsc::channel();
        self.scan = Some(recv);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for (session, pid) in targets {
                if let Some((pr, title)) = process_directory(pid)
                    .as_deref()
                    .and_then(cli::for_checkout)
                {
                    if send.send(BranchMatch { session, pr, title }).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
            drop(send);
            ctx.request_repaint();
        });
    }

    fn load_details(&mut self, ctx: &egui::Context, pr: &PullRequest) {
        if matches!(self.details.get(pr), Some(DetailLoad::Loading(_))) {
            return;
        }
        let (send, recv) = mpsc::channel();
        self.details.insert(pr.clone(), DetailLoad::Loading(recv));
        let pr = pr.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(cli::details(&pr));
            ctx.request_repaint();
        });
    }

    fn pending_details(&self) -> usize {
        self.details
            .values()
            .filter(|state| matches!(state, DetailLoad::Loading(_)))
            .count()
    }

    pub fn ui(&mut self, ui: &mut Ui, workspace: &Workspace) {
        let palette = Palette::for_ui(ui);
        let sessions = workspace.github_sessions();
        self.scan_checkouts(ui.ctx(), &sessions);

        ui.horizontal(|ui| {
            ui.heading("GitHub");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !sessions.is_empty() && self.scan.is_none(),
                        Button::new("Refresh"),
                    )
                    .clicked()
                {
                    self.refresh();
                    self.details
                        .retain(|_, state| matches!(state, DetailLoad::Loading(_)));
                    ui.ctx().request_repaint();
                }
                if self.scan.is_some() {
                    ui.spinner().on_hover_text("Checking session branches");
                }
            });
        });

        if sessions.is_empty() {
            self.session = None;
            self.selected = None;
            ui.label(RichText::new("Linked pull requests (0)").strong());
            ui.label(RichText::new("Open a terminal session to see its pull requests.").weak());
            return;
        }
        if !sessions
            .iter()
            .any(|session| Some(session.key) == self.session)
        {
            self.session = None;
        }
        ScrollArea::vertical()
            .id_salt("github-sessions")
            .max_height(92.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(self.session.is_none(), "All sessions")
                        .clicked()
                    {
                        self.session = None;
                    }
                    for session in &sessions {
                        let selected = self.session == Some(session.key);
                        if ui
                            .add(Button::selectable(selected, &session.label).truncate())
                            .on_hover_text(&session.label)
                            .clicked()
                        {
                            self.session = Some(session.key);
                        }
                    }
                });
            });
        ui.separator();

        let mut seen = HashSet::new();
        let pull_requests: Vec<_> = sessions
            .iter()
            .filter(|session| self.session.is_none_or(|key| key == session.key))
            .flat_map(|session| session.pull_requests.iter().rev())
            .filter(|pr| seen.insert(*pr))
            .collect();
        if self.selected.as_ref().is_some_and(|pr| !seen.contains(pr)) {
            self.selected = None;
        }

        ui.label(RichText::new(format!("Linked pull requests ({})", pull_requests.len())).strong());
        if pull_requests.is_empty() {
            let text = if self.scan.is_some() {
                "Looking for pull requests on session branches…"
            } else {
                "No pull requests linked yet. Print a GitHub PR link in the terminal or refresh after switching branches."
            };
            ui.label(RichText::new(text).color(palette.text_secondary));
            return;
        }

        let mut visible = Vec::new();
        let list_height = (ui.available_height() * 0.35).clamp(52.0, 200.0);
        ScrollArea::vertical()
            .id_salt("pull-requests")
            .max_height(list_height)
            .show(ui, |ui| {
                for pr in pull_requests {
                    let id = format!("{} #{}", pr.repository(), pr.number);
                    let label = self
                        .titles
                        .get(pr)
                        .map_or_else(|| id.clone(), |title| format!("{id}  {title}"));
                    let selected = self.selected.as_ref() == Some(pr);
                    let row = ui.add(Button::selectable(selected, &label).wrap());
                    if row.clicked() {
                        self.selected = Some(pr.clone());
                    }
                    if let Some(DetailLoad::Loaded(details)) = self.details.get(pr) {
                        ui.label(RichText::new(list_metadata(details)).small().weak());
                    } else if ui.is_rect_visible(row.rect) && !self.details.contains_key(pr) {
                        visible.push(pr.clone());
                    }
                }
            });
        // Prefer the selected PR, then fetch rows the user can currently see.
        let mut available = MAX_DETAIL_REQUESTS.saturating_sub(self.pending_details());
        for pr in self.selected.clone().into_iter().chain(visible) {
            if available == 0 {
                break;
            }
            if !self.details.contains_key(&pr) {
                self.load_details(ui.ctx(), &pr);
                available -= 1;
            }
        }
        ui.separator();

        if let Some(pr) = self.selected.clone() {
            self.show_details(ui, &pr);
        } else {
            ui.label(RichText::new("Select a pull request to view it here.").weak());
        }
    }

    fn show_details(&mut self, ui: &mut Ui, pr: &PullRequest) {
        ui.hyperlink_to("Open on GitHub ↗", pr.url());
        ScrollArea::vertical()
            .id_salt(("pull-request-detail", pr))
            .show(ui, |ui| match self.details.get(pr) {
                Some(DetailLoad::Loaded(details)) => show_loaded_details(ui, details),
                Some(DetailLoad::Failed(error)) => {
                    ui.label(RichText::new(error).color(Palette::for_ui(ui).critical));
                    if ui
                        .add_enabled(
                            self.pending_details() < MAX_DETAIL_REQUESTS,
                            Button::new("Retry"),
                        )
                        .clicked()
                    {
                        self.load_details(ui.ctx(), pr);
                    }
                }
                _ => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading pull request…");
                    });
                }
            });
    }

    #[cfg(test)]
    pub fn preview_details(&mut self, url: &str, response: serde_json::Value) {
        let pr = PullRequest::in_text(url).next().unwrap();
        let (send, recv) = mpsc::channel();
        send.send(Ok(serde_json::from_value(response).unwrap()))
            .unwrap();
        self.details.insert(pr, DetailLoad::Loading(recv));
    }
}

fn list_metadata(details: &cli::Details) -> String {
    let mut fields = vec![details.state_label().to_owned()];
    if let Some(author) = &details.author {
        fields.push(format!("@{}", author.login));
    }
    if let Some(review) = details.review_label() {
        fields.push(review.to_owned());
    }
    let noun = if details.changed_files == 1 {
        "file"
    } else {
        "files"
    };
    fields.push(format!("{} {noun}", details.changed_files));
    if let Some(date) = details.updated_date() {
        fields.push(format!("Updated {date}"));
    }
    fields.join(" · ")
}

fn show_loaded_details(ui: &mut Ui, details: &cli::Details) {
    ui.heading(&details.title);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(details.state_label()).strong());
        if let Some(author) = &details.author {
            ui.label(RichText::new(&author.login).weak());
        }
        ui.label(
            RichText::new(format!(
                "{} → {}",
                details.head_ref_name, details.base_ref_name
            ))
            .monospace(),
        );
        if let Some(review) = details.review_label() {
            ui.label(review);
        }
        if let Some(date) = details.updated_date() {
            ui.label(RichText::new(format!("Updated {date}")).weak());
        }
    });
    if !details.body.trim().is_empty() {
        ui.add_space(6.0);
        ui.add(egui::Label::new(&details.body).selectable(true));
    }
    ui.separator();
    ui.label(RichText::new(format!("Files changed ({})", details.changed_files)).strong());
    ui.label(RichText::new(format!("+{}  −{}", details.additions, details.deletions)).monospace());
    for file in &details.files {
        ui.add(
            egui::Label::new(RichText::new(&file.path).monospace())
                .wrap()
                .selectable(true),
        );
    }
    if details.files.len() < details.changed_files {
        ui.label(RichText::new("Open on GitHub to see the full file list.").weak());
    }
}
