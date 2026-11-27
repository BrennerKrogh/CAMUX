//! Session-linked pull requests and their details.

mod cli;
mod pull_request;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, Align, Button, Layout, RichText, ScrollArea, Ui};

use crate::theme::Palette;
use crate::tracker::clock;
use crate::workspace::{GitHubSession, SessionKey, Workspace, process_directory};

pub use cli::gh_executable;
pub use pull_request::PullRequest;

const MAX_DETAIL_REQUESTS: usize = 3;
const MAX_UNREAD_REQUESTS: usize = 3;

#[derive(Default)]
pub struct GitHub {
    session: Option<SessionKey>,
    selected: Option<PullRequest>,
    titles: HashMap<PullRequest, String>,
    details: HashMap<PullRequest, DetailLoad>,
    unread: HashMap<String, UnreadLoad>,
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

enum UnreadLoad {
    Loading(Receiver<HashSet<u64>>),
    Ready(HashSet<u64>),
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
        for state in self.unread.values_mut() {
            let UnreadLoad::Loading(recv) = state else {
                continue;
            };
            *state = match recv.try_recv() {
                Ok(unread) => UnreadLoad::Ready(unread),
                Err(TryRecvError::Disconnected) => UnreadLoad::Ready(HashSet::new()),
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

    fn load_unread(&mut self, ctx: &egui::Context, repositories: Vec<String>) {
        let pending = self
            .unread
            .values()
            .filter(|state| matches!(state, UnreadLoad::Loading(_)))
            .count();
        let mut available = MAX_UNREAD_REQUESTS.saturating_sub(pending);
        for repo in repositories {
            if available == 0 {
                break;
            }
            if self.unread.contains_key(&repo) {
                continue;
            }
            let (send, recv) = mpsc::channel();
            self.unread.insert(repo.clone(), UnreadLoad::Loading(recv));
            available -= 1;
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                if let Ok(unread) = cli::unread_pull_requests(&repo) {
                    let _ = send.send(unread);
                }
                drop(send);
                ctx.request_repaint();
            });
        }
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
                    self.unread
                        .retain(|_, state| matches!(state, UnreadLoad::Loading(_)));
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
        let mut unread_repositories = Vec::new();
        let now = clock::now();
        ui.ctx().request_repaint_after(Duration::from_secs(30));
        let list_height = (ui.available_height() * 0.35).clamp(52.0, 200.0);
        ScrollArea::vertical()
            .id_salt("pull-requests")
            .max_height(list_height)
            .show(ui, |ui| {
                for pr in pull_requests {
                    let repo = pr.repository();
                    let unread = matches!(self.unread.get(&repo), Some(UnreadLoad::Ready(numbers)) if numbers.contains(&pr.number));
                    let details = match self.details.get(pr) {
                        Some(DetailLoad::Loaded(details)) => Some(details),
                        _ => None,
                    };
                    let title = self.titles.get(pr).map(String::as_str);
                    let label = pull_request_label(ui, pr, &repo, title, details, unread, now);
                    let selected = self.selected.as_ref() == Some(pr);
                    let row = ui.add(Button::selectable(selected, label).wrap());
                    if row.clicked() {
                        self.selected = Some(pr.clone());
                    }
                    if ui.is_rect_visible(row.rect) {
                        if !self.details.contains_key(pr) {
                            visible.push(pr.clone());
                        }
                        if !self.unread.contains_key(&repo) {
                            unread_repositories.push(repo);
                        }
                    }
                }
            });
        self.load_unread(ui.ctx(), unread_repositories);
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

    #[cfg(test)]
    pub fn preview_unread(&mut self, repo: &str, numbers: &[u64]) {
        self.unread.insert(
            repo.to_owned(),
            UnreadLoad::Ready(numbers.iter().copied().collect()),
        );
    }
}

fn pull_request_label(
    ui: &Ui,
    pr: &PullRequest,
    repo: &str,
    title: Option<&str>,
    details: Option<&cli::Details>,
    unread: bool,
    now: i64,
) -> egui::text::LayoutJob {
    let palette = Palette::for_ui(ui);
    let mut label = egui::text::LayoutJob::default();
    let mut metadata = vec![format!("#{}", pr.number), repo.to_owned()];
    if let Some(details) = details {
        append_metadata(&mut metadata, details, now);
    }
    if unread {
        metadata.push("Unread".to_owned());
    }
    label.append(
        &metadata.join(" · "),
        0.0,
        egui::TextFormat {
            font_id: egui::TextStyle::Small.resolve(ui.style()),
            color: palette.text_secondary,
            ..Default::default()
        },
    );
    if let Some(title) = title {
        label.append(
            &format!("\n{title}"),
            0.0,
            egui::TextFormat {
                font_id: egui::TextStyle::Body.resolve(ui.style()),
                color: palette.text,
                ..Default::default()
            },
        );
    }
    label
}

fn append_metadata(fields: &mut Vec<String>, details: &cli::Details, now: i64) {
    let opened = details.created_at.as_deref().and_then(|at| age(at, now));
    match (&details.author, opened) {
        (Some(author), Some(age)) => fields.push(format!("{} opened {age}", author.login)),
        (Some(author), None) => fields.push(author.login.clone()),
        (None, Some(age)) => fields.push(format!("Opened {age}")),
        (None, None) => {}
    }
    fields.push(details.state_label().to_owned());
    if let Some(review) = details.review_label() {
        fields.push(review.to_owned());
    }
    if let Some(count) = details.total_comments_count.filter(|&count| count > 0) {
        let noun = if count == 1 { "comment" } else { "comments" };
        fields.push(format!("{count} {noun}"));
    }
    if let Some(checks) = details.checks.as_ref().and_then(cli::Checks::label) {
        fields.push(checks);
    }
    if let Some(stack) = &details.stack {
        fields.push(format!("Stack {} of {}", stack.position, stack.size));
    }
    if !details.assignees.is_empty() {
        fields.push(format!("Assigned to {}", details.assignees.join(", ")));
    }
    if !details.labels.is_empty() {
        fields.push(details.labels.join(", "));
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
}

fn age(at: &str, now: i64) -> Option<String> {
    let seconds = now.saturating_sub(clock::parse_iso(at)?).max(0);
    let (count, unit) = match seconds {
        0..60 => return Some("just now".to_owned()),
        60..3600 => (seconds / 60, "minute"),
        3600..86400 => (seconds / 3600, "hour"),
        _ => (seconds / clock::DAY, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    Some(format!("{count} {unit}{plural} ago"))
}

#[cfg(test)]
#[test]
fn opening_age_uses_elapsed_minutes_hours_and_days() {
    let opened = "2026-11-26T19:00:00Z";
    let at = clock::parse_iso(opened).unwrap();
    for (seconds, expected) in [
        (3, "just now"),
        (60, "1 minute ago"),
        (180, "3 minutes ago"),
        (3 * 3600, "3 hours ago"),
        (clock::DAY, "1 day ago"),
    ] {
        assert_eq!(age(opened, at + seconds).as_deref(), Some(expected));
    }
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
