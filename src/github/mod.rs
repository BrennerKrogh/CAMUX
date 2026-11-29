//! Session-linked pull requests and their details.

mod cli;
mod conversation;
mod diff;
mod markdown;
mod pull_request;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, Align, Button, Layout, RichText, ScrollArea, Sense, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

use crate::theme::Palette;
use crate::tracker::clock;
use crate::workspace::{GitHubSession, SessionKey, Workspace, process_directory};

pub use cli::gh_executable;
pub(crate) use cli::{
    DayPullRequest, changed_paths, checkout_repository, day_pull_requests, open_pull_requests,
};
pub use pull_request::PullRequest;

const MAX_DETAIL_REQUESTS: usize = 3;
const MAX_UNREAD_REQUESTS: usize = 3;

#[derive(Default)]
pub struct GitHub {
    session: Option<SessionKey>,
    selected: Option<PullRequest>,
    titles: HashMap<PullRequest, String>,
    details: HashMap<PullRequest, DetailLoad>,
    /// Each PR's diffs, fetched the first time one of its files is opened.
    patches: HashMap<PullRequest, PatchLoad>,
    /// Each PR's comments, reviews and review threads, fetched when the PR
    /// is opened.
    conversations: HashMap<PullRequest, ConversationLoad>,
    markdown: CommonMarkCache,
    unread: HashMap<String, UnreadLoad>,
    scanned: Vec<SessionKey>,
    scan: Option<Receiver<ScanFound>>,
    refresh: bool,
    view: View,
    /// The GitHub repository each session's checkout belongs to.
    repositories: HashMap<SessionKey, String>,
    /// The repository picked in the Repository view.
    repository: Option<String>,
    /// The Repository view lists every pull request, not just open ones.
    all_states: bool,
    /// Pull requests listed per (repository, all states).
    listings: HashMap<(String, bool), Listing>,
    /// Pull requests opened from elsewhere in camux that no session links
    /// to; listed with the linked ones.
    opened: Vec<PullRequest>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    /// Pull requests linked to sessions.
    #[default]
    Linked,
    /// A repository's pull requests, most recently updated first.
    Repository,
}

enum ScanFound {
    Branch {
        session: SessionKey,
        pr: PullRequest,
        title: String,
    },
    Repository {
        session: SessionKey,
        repo: String,
    },
}

#[derive(Default)]
struct Listing {
    items: Vec<(PullRequest, cli::ListedPullRequest)>,
    total: u64,
    /// Cursor for the next page; `None` once everything is loaded.
    next: Option<String>,
    /// Whether the first page has arrived.
    started: bool,
    loading: Option<Receiver<Result<cli::PullRequestPage, String>>>,
    error: Option<String>,
}

enum DetailLoad {
    Loading(Receiver<Result<cli::Details, String>>),
    Loaded(Box<cli::Details>),
    Failed(String),
}

enum ConversationLoad {
    Loading(Receiver<Result<cli::Conversation, String>>),
    Loaded(Box<cli::Conversation>),
    Failed(String),
}

enum PatchLoad {
    Loading(Receiver<Result<Vec<cli::FilePatch>, String>>),
    Loaded(Vec<LoadedPatch>),
    Failed(String),
}

struct LoadedPatch {
    file: cli::FilePatch,
    rows: Vec<diff::Row>,
}

enum UnreadLoad {
    Loading(Receiver<HashSet<u64>>),
    Ready(HashSet<u64>),
}

impl GitHub {
    pub fn refresh(&mut self) {
        self.refresh = true;
    }

    /// Shows `pr` in the Linked view, adding it there if no session links
    /// to it.
    pub fn open(&mut self, pr: PullRequest) {
        self.view = View::Linked;
        self.session = None;
        if !self.opened.contains(&pr) {
            self.opened.push(pr.clone());
        }
        self.selected = Some(pr);
    }

    pub fn tick(&mut self, workspace: &mut Workspace) {
        if let Some(scan) = &self.scan {
            loop {
                match scan.try_recv() {
                    Ok(ScanFound::Branch { session, pr, title }) => {
                        self.titles.insert(pr.clone(), title);
                        workspace.link_pull_request(session, pr);
                    }
                    Ok(ScanFound::Repository { session, repo }) => {
                        self.repositories.insert(session, repo);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.scan = None;
                        break;
                    }
                }
            }
        }
        for listing in self.listings.values_mut() {
            let Some(recv) = &listing.loading else {
                continue;
            };
            match recv.try_recv() {
                Ok(Ok(page)) => {
                    listing.started = true;
                    listing.total = page.total;
                    listing.next = page.next;
                    listing.error = None;
                    let known: HashSet<PullRequest> =
                        listing.items.iter().map(|(pr, _)| pr.clone()).collect();
                    for item in page.items {
                        let pr = PullRequest::in_text(&item.url).next();
                        if let Some(pr) = pr
                            && !known.contains(&pr)
                        {
                            self.titles.insert(pr.clone(), item.title.clone());
                            listing.items.push((pr, item));
                        }
                    }
                }
                Ok(Err(error)) => listing.error = Some(error),
                Err(TryRecvError::Disconnected) => {
                    listing.error = Some("The GitHub lookup stopped unexpectedly.".to_owned());
                }
                Err(TryRecvError::Empty) => continue,
            }
            listing.loading = None;
        }
        for (pr, state) in &mut self.details {
            let DetailLoad::Loading(recv) = state else {
                continue;
            };
            *state = match recv.try_recv() {
                Ok(Ok(mut details)) => {
                    self.titles.insert(pr.clone(), details.title.clone());
                    details.body_markdown = markdown::prepare(&details.body, &pr.repository());
                    DetailLoad::Loaded(Box::new(details))
                }
                Ok(Err(error)) => DetailLoad::Failed(error),
                Err(TryRecvError::Disconnected) => {
                    DetailLoad::Failed("The GitHub lookup stopped unexpectedly.".to_owned())
                }
                Err(TryRecvError::Empty) => continue,
            };
        }
        for (pr, state) in &mut self.conversations {
            let ConversationLoad::Loading(recv) = state else {
                continue;
            };
            *state = match recv.try_recv() {
                Ok(Ok(mut loaded)) => {
                    conversation::prepare(&mut loaded, &pr.repository());
                    ConversationLoad::Loaded(Box::new(loaded))
                }
                Ok(Err(error)) => ConversationLoad::Failed(error),
                Err(TryRecvError::Disconnected) => ConversationLoad::Failed(
                    "The GitHub lookup stopped unexpectedly.".to_owned(),
                ),
                Err(TryRecvError::Empty) => continue,
            };
        }
        for state in self.patches.values_mut() {
            let PatchLoad::Loading(recv) = state else {
                continue;
            };
            *state = match recv.try_recv() {
                Ok(Ok(files)) => PatchLoad::Loaded(
                    files
                        .into_iter()
                        .map(|file| LoadedPatch {
                            rows: file.patch.as_deref().map(diff::parse).unwrap_or_default(),
                            file,
                        })
                        .collect(),
                ),
                Ok(Err(error)) => PatchLoad::Failed(error),
                Err(TryRecvError::Disconnected) => {
                    PatchLoad::Failed("The GitHub lookup stopped unexpectedly.".to_owned())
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
                let Some(directory) = process_directory(pid) else {
                    continue;
                };
                if let Some(repo) = cli::checkout_repository(&directory) {
                    if send.send(ScanFound::Repository { session, repo }).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                if let Some((pr, title)) = cli::for_checkout(&directory) {
                    if send.send(ScanFound::Branch { session, pr, title }).is_err() {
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

    fn load_conversation(&mut self, ctx: &egui::Context, pr: &PullRequest) {
        if matches!(self.conversations.get(pr), Some(ConversationLoad::Loading(_))) {
            return;
        }
        let (send, recv) = mpsc::channel();
        self.conversations
            .insert(pr.clone(), ConversationLoad::Loading(recv));
        let pr = pr.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(cli::conversation(&pr));
            ctx.request_repaint();
        });
    }

    fn load_patches(&mut self, ctx: &egui::Context, pr: &PullRequest) {
        if matches!(self.patches.get(pr), Some(PatchLoad::Loading(_))) {
            return;
        }
        let (send, recv) = mpsc::channel();
        self.patches.insert(pr.clone(), PatchLoad::Loading(recv));
        let pr = pr.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(cli::patches(&pr));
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
                    self.patches
                        .retain(|_, state| matches!(state, PatchLoad::Loading(_)));
                    self.conversations
                        .retain(|_, state| matches!(state, ConversationLoad::Loading(_)));
                    self.unread
                        .retain(|_, state| matches!(state, UnreadLoad::Loading(_)));
                    self.listings.retain(|_, listing| listing.loading.is_some());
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
        let opened = self.opened.clone();
        let pull_requests: Vec<_> = sessions
            .iter()
            .filter(|session| self.session.is_none_or(|key| key == session.key))
            .flat_map(|session| session.pull_requests.iter().rev())
            .chain(opened.iter().rev().filter(|_| self.session.is_none()))
            .filter(|pr| seen.insert(*pr))
            .collect();
        let repositories = self.repositories_for(&sessions, &pull_requests);
        ui.horizontal(|ui| {
            let linked = format!("Linked ({})", pull_requests.len());
            if ui
                .selectable_label(self.view == View::Linked, linked)
                .on_hover_text("Pull requests linked to sessions")
                .clicked()
                && self.view != View::Linked
            {
                self.view = View::Linked;
                self.selected = None;
            }
            let repository = ui
                .add_enabled(
                    !repositories.is_empty(),
                    Button::selectable(self.view == View::Repository, "Repository"),
                )
                .on_hover_text("Every pull request in the sessions' repositories")
                .on_disabled_hover_text("No GitHub repository found for these sessions");
            if repository.clicked() && self.view != View::Repository {
                self.view = View::Repository;
                self.selected = None;
            }
        });
        if self.view == View::Repository && repositories.is_empty() && self.scan.is_none() {
            self.view = View::Linked;
        }
        if self.view == View::Repository {
            self.repository_list(ui, &repositories, &palette);
            self.finish(ui, Vec::new());
            return;
        }
        if self.selected.as_ref().is_some_and(|pr| !seen.contains(pr)) {
            self.selected = None;
        }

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
                        Some(DetailLoad::Loaded(details)) => Some(&**details),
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
        self.finish(ui, visible);
    }

    /// Details for the selected PR and the visible rows, then the selected
    /// PR itself.
    fn finish(&mut self, ui: &mut Ui, visible: Vec<PullRequest>) {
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

    /// Repositories of the shown sessions' checkouts and linked PRs.
    fn repositories_for(
        &self,
        sessions: &[GitHubSession],
        linked: &[&PullRequest],
    ) -> Vec<String> {
        let mut repositories: Vec<String> = sessions
            .iter()
            .filter(|session| self.session.is_none_or(|key| key == session.key))
            .filter_map(|session| self.repositories.get(&session.key).cloned())
            .chain(linked.iter().map(|pr| pr.repository()))
            .collect();
        let mut seen = HashSet::new();
        repositories.retain(|repo| seen.insert(repo.to_ascii_lowercase()));
        repositories
    }

    fn load_listing(&mut self, ctx: &egui::Context, repo: &str, all_states: bool) {
        let listing = self
            .listings
            .entry((repo.to_owned(), all_states))
            .or_default();
        if listing.loading.is_some() || (listing.started && listing.next.is_none()) {
            return;
        }
        let (send, recv) = mpsc::channel();
        listing.loading = Some(recv);
        let after = listing.next.clone();
        let repo = repo.to_owned();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(cli::repository_pull_requests(
                &repo,
                !all_states,
                after.as_deref(),
            ));
            ctx.request_repaint();
        });
    }

    /// The Repository view's list. Returns the rows on screen.
    /// The Repository view's list.
    fn repository_list(
        &mut self,
        ui: &mut Ui,
        repositories: &[String],
        palette: &Palette,
    ) {
        if self
            .repository
            .as_ref()
            .is_none_or(|repo| !repositories.contains(repo))
        {
            self.repository = repositories.first().cloned();
        }
        let Some(repo) = self.repository.clone() else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking for the sessions' repositories…");
            });
            return;
        };
        ui.horizontal_wrapped(|ui| {
            if repositories.len() > 1 {
                for candidate in repositories {
                    if ui
                        .selectable_label(candidate == &repo, candidate)
                        .clicked()
                        && candidate != &repo
                    {
                        self.repository = Some(candidate.clone());
                        self.selected = None;
                    }
                }
                ui.separator();
            }
            for (all, label) in [(false, "Open"), (true, "All")] {
                if ui.selectable_label(self.all_states == all, label).clicked()
                    && self.all_states != all
                {
                    self.all_states = all;
                    self.selected = None;
                }
            }
        });
        let key = (repo.clone(), self.all_states);
        if !self.listings.contains_key(&key) {
            self.load_listing(ui.ctx(), &repo, self.all_states);
        }
        let Some(listing) = self.listings.get(&key) else {
            return;
        };
        let loading = listing.loading.is_some();
        let error = listing.error.clone();
        let has_more = listing.next.is_some();
        let (shown, total) = (listing.items.len(), listing.total);
        if !listing.started {
            match &error {
                Some(error) => {
                    ui.label(RichText::new(error).color(palette.critical));
                    if ui.button("Retry").clicked() {
                        self.load_listing(ui.ctx(), &repo, self.all_states);
                    }
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Loading {repo} pull requests…"));
                    });
                }
            }
            return;
        }
        let kind = if self.all_states { "" } else { "open " };
        ui.label(
            RichText::new(format!("{shown} of {total} {kind}pull requests in {repo}"))
                .color(palette.text_secondary),
        );
        if shown == 0 {
            return;
        }

        let now = clock::now();
        let unread = match self.unread.get(&repo) {
            Some(UnreadLoad::Ready(numbers)) => Some(numbers),
            _ => None,
        };
        let mut clicked = None;
        let mut load_more = false;
        let list_height = (ui.available_height() * 0.4).clamp(52.0, 320.0);
        ScrollArea::vertical()
            .id_salt(("repository-pull-requests", &repo, self.all_states))
            .max_height(list_height)
            .show(ui, |ui| {
                for (pr, item) in &listing.items {
                    let unread = unread.is_some_and(|numbers| numbers.contains(&pr.number));
                    let label = listed_label(ui, pr, item, unread, now);
                    let selected = self.selected.as_ref() == Some(pr);
                    if ui.add(Button::selectable(selected, label).wrap()).clicked() {
                        clicked = Some(pr.clone());
                    }
                }
                if has_more || error.is_some() {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if let Some(error) = &error {
                            ui.label(RichText::new(error).color(palette.critical));
                        }
                        let remaining = total.saturating_sub(shown as u64) as usize;
                        let label = format!("Load {} more", remaining.min(cli::PAGE_SIZE));
                        if ui.add_enabled(!loading, Button::new(label)).clicked() {
                            load_more = true;
                        }
                        if loading {
                            ui.spinner();
                        }
                    });
                }
            });
        if let Some(pr) = clicked {
            self.selected = Some(pr);
        }
        if load_more {
            self.load_listing(ui.ctx(), &repo, self.all_states);
        }
        if !self.unread.contains_key(&repo) {
            self.load_unread(ui.ctx(), vec![repo]);
        }
    }

    fn show_details(&mut self, ui: &mut Ui, pr: &PullRequest) {
        if !self.conversations.contains_key(pr) {
            self.load_conversation(ui.ctx(), pr);
        }
        ui.hyperlink_to("Open on GitHub ↗", pr.url());
        ScrollArea::vertical()
            .id_salt(("pull-request-detail", pr))
            .show(ui, |ui| match self.details.get(pr) {
                Some(DetailLoad::Loaded(details)) => {
                    let mut patch_request = PatchRequest::None;
                    let mut retry_conversation = false;
                    show_loaded_details(
                        ui,
                        pr,
                        details,
                        &mut self.markdown,
                        self.patches.get(pr),
                        &mut patch_request,
                        self.conversations.get(pr),
                        &mut retry_conversation,
                    );
                    if retry_conversation {
                        self.load_conversation(ui.ctx(), pr);
                    }
                    let load = match patch_request {
                        PatchRequest::None => false,
                        PatchRequest::Needed => !self.patches.contains_key(pr),
                        PatchRequest::Retry => true,
                    };
                    if load {
                        self.load_patches(ui.ctx(), pr);
                    }
                }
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

fn listed_label(
    ui: &Ui,
    pr: &PullRequest,
    item: &cli::ListedPullRequest,
    unread: bool,
    now: i64,
) -> egui::text::LayoutJob {
    let palette = Palette::for_ui(ui);
    let mut metadata = vec![format!("#{}", pr.number)];
    if let Some(author) = &item.author {
        metadata.push(author.login.clone());
    }
    metadata.push(item.state_label().to_owned());
    if let Some(age) = item.updated_at.as_deref().and_then(|at| age(at, now)) {
        metadata.push(format!("updated {age}"));
    }
    if unread {
        metadata.push("Unread".to_owned());
    }
    let mut label = egui::text::LayoutJob::default();
    label.append(
        &metadata.join(" · "),
        0.0,
        egui::TextFormat {
            font_id: egui::TextStyle::Small.resolve(ui.style()),
            color: palette.text_secondary,
            ..Default::default()
        },
    );
    label.append(
        &format!("\n{}", item.title),
        0.0,
        egui::TextFormat {
            font_id: egui::TextStyle::Body.resolve(ui.style()),
            color: palette.text,
            ..Default::default()
        },
    );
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

#[allow(clippy::too_many_arguments)]
fn show_loaded_details(
    ui: &mut Ui,
    pr: &PullRequest,
    details: &cli::Details,
    markdown: &mut CommonMarkCache,
    patches: Option<&PatchLoad>,
    patch_request: &mut PatchRequest,
    conversation: Option<&ConversationLoad>,
    retry_conversation: &mut bool,
) {
    let palette = Palette::for_ui(ui);
    ui.heading(&details.title);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(details.state_label())
                .strong()
                .color(palette.text),
        );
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
        let body = if details.body_markdown.is_empty() {
            markdown::prepare(&details.body, &pr.repository())
        } else {
            details.body_markdown.clone()
        };
        let width = ui.available_width().max(1.0) as usize;
        ui.push_id(("pr-body", pr), |ui| {
            // The viewer draws bullets and bold text in the "strong" text
            // color, which these themes use for text on the accent color.
            ui.visuals_mut().override_text_color = None;
            ui.visuals_mut().widgets.active.fg_stroke.color = palette.text;
            CommonMarkViewer::new()
                .max_image_width(Some(width))
                .show(ui, markdown, &body);
        });
    }
    ui.separator();

    // Conversation: comments, reviews and review threads.
    let loaded_conversation = match conversation {
        Some(ConversationLoad::Loaded(loaded)) => Some(&**loaded),
        _ => None,
    };
    let conversation_id = ui.make_persistent_id(("pr-conversation", pr));
    let conversation_open = ui
        .data(|data| data.get_temp::<bool>(conversation_id))
        .unwrap_or(true);
    let title = match loaded_conversation {
        Some(loaded) => format!("Conversation ({})", conversation::count(loaded)),
        None => "Conversation".to_owned(),
    };
    let toggle = ui
        .horizontal(|ui| {
            let arrow = if conversation_open { "⏷" } else { "⏵" };
            ui.label(RichText::new(arrow).color(palette.text_secondary));
            ui.label(RichText::new(title).strong().color(palette.text));
        })
        .response
        .interact(Sense::click());
    if toggle.clicked() {
        ui.data_mut(|data| data.insert_temp(conversation_id, !conversation_open));
    }
    if conversation_open {
        ui.add_space(4.0);
        match conversation {
            Some(ConversationLoad::Loaded(loaded)) => {
                conversation::show_timeline(ui, loaded, markdown, conversation_id);
            }
            Some(ConversationLoad::Failed(error)) => {
                ui.label(RichText::new(error).color(palette.critical));
                if ui.button("Retry").clicked() {
                    *retry_conversation = true;
                }
            }
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Loading comments…").color(palette.text_secondary));
                });
            }
        }
    }
    ui.separator();

    let files = file_entries(details, patches);
    let total = details.changed_files.max(files.len());
    let ids: Vec<egui::Id> = files
        .iter()
        .map(|file| ui.make_persistent_id(("pr-file", pr, file.path)))
        .collect();
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Files changed ({total})"))
                .strong()
                .color(palette.text),
        );
        ui.label(
            RichText::new(format!("+{}", details.additions))
                .monospace()
                .color(palette.good),
        );
        ui.label(
            RichText::new(format!("−{}", details.deletions))
                .monospace()
                .color(palette.critical),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let any_open = ids.iter().any(|id| is_open(ui, *id));
            let (label, open) = if any_open {
                ("Collapse all", false)
            } else {
                ("Expand all", true)
            };
            if ui.small_button(label).clicked() {
                for id in &ids {
                    ui.data_mut(|data| data.insert_temp(*id, open));
                }
            }
        });
    });
    ui.add_space(4.0);

    for (file, id) in files.iter().zip(ids) {
        let open = is_open(ui, id);
        // Review threads still attached to this file's current diff.
        let threads: Vec<&cli::Thread> = loaded_conversation
            .map(|loaded| {
                loaded
                    .threads
                    .iter()
                    .filter(|thread| thread.path == file.path)
                    .collect()
            })
            .unwrap_or_default();
        let comments: usize = threads.iter().map(|thread| thread.comments.len()).sum();
        if file_header(ui, &palette, file, open, comments).clicked() {
            ui.data_mut(|data| data.insert_temp(id, !open));
        }
        if !open {
            continue;
        }
        if *patch_request == PatchRequest::None {
            *patch_request = PatchRequest::Needed;
        }
        ui.add_space(2.0);
        match patches {
            Some(PatchLoad::Loaded(loaded)) => {
                match loaded.iter().find(|patch| patch.file.filename == file.path) {
                    Some(patch) if patch.file.patch.is_some() => {
                        // Each current thread goes under the line it is on;
                        // the rest (outdated, or on lines outside the diff)
                        // follow the diff.
                        let mut placed: Vec<(usize, &cli::Thread)> = Vec::new();
                        let mut elsewhere: Vec<&cli::Thread> = Vec::new();
                        for thread in &threads {
                            let row = thread.line.filter(|_| !thread.is_outdated).and_then(|line| {
                                diff::row_for_line(&patch.rows, thread.diff_side != "LEFT", line)
                            });
                            match row {
                                Some(row) => placed.push((row, thread)),
                                None => elsewhere.push(thread),
                            }
                        }
                        let after: Vec<usize> = placed.iter().map(|(row, _)| *row).collect();
                        diff::show_with_inserts(ui, &patch.rows, id, &after, &mut |ui, row| {
                            for (index, (_, thread)) in placed
                                .iter()
                                .enumerate()
                                .filter(|(_, (at, _))| *at == row)
                            {
                                conversation::show_thread(
                                    ui,
                                    thread,
                                    markdown,
                                    false,
                                    id.with(("thread", index)),
                                );
                            }
                        });
                        for (index, thread) in elsewhere.into_iter().enumerate() {
                            ui.add_space(4.0);
                            conversation::show_thread(
                                ui,
                                thread,
                                markdown,
                                true,
                                id.with(("other-thread", index)),
                            );
                        }
                    }
                    Some(_) => {
                        ui.label(
                            RichText::new("Binary file, or a diff too large for GitHub to show.")
                                .color(palette.text_secondary),
                        );
                    }
                    None => {
                        ui.label(
                            RichText::new("GitHub did not return this file's changes.")
                                .color(palette.text_secondary),
                        );
                    }
                }
            }
            Some(PatchLoad::Failed(error)) => {
                ui.label(RichText::new(error).color(palette.critical));
                if ui.button("Retry").clicked() {
                    *patch_request = PatchRequest::Retry;
                }
            }
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Loading changes…").color(palette.text_secondary));
                });
            }
        }
        ui.add_space(6.0);
    }
    if patches.is_none() && files.len() < details.changed_files {
        ui.label(
            RichText::new("Open any file to load the rest of the list.").weak(),
        );
    }
}

/// Whether the PR's diffs should be fetched after drawing.
#[derive(PartialEq, Eq)]
enum PatchRequest {
    None,
    /// A file is open; fetch if not fetched yet.
    Needed,
    /// The last fetch failed and Retry was clicked.
    Retry,
}

/// One row of the "Files changed" list.
struct FileEntry<'a> {
    path: &'a str,
    previous: Option<&'a str>,
    additions: u64,
    deletions: u64,
    /// added, removed, modified, renamed, ...
    status: String,
}

/// The changed files, from the full diff list once it has loaded (it has
/// every file and renames), otherwise from the first 100 in the details.
fn file_entries<'a>(details: &'a cli::Details, patches: Option<&'a PatchLoad>) -> Vec<FileEntry<'a>> {
    if let Some(PatchLoad::Loaded(loaded)) = patches {
        return loaded
            .iter()
            .map(|patch| FileEntry {
                path: &patch.file.filename,
                previous: patch.file.previous_filename.as_deref(),
                additions: patch.file.additions,
                deletions: patch.file.deletions,
                status: patch.file.status.to_ascii_lowercase(),
            })
            .collect();
    }
    details
        .files
        .iter()
        .map(|file| FileEntry {
            path: &file.path,
            previous: None,
            additions: file.additions,
            deletions: file.deletions,
            status: file.change_type.to_ascii_lowercase(),
        })
        .collect()
}

fn is_open(ui: &Ui, id: egui::Id) -> bool {
    ui.data(|data| data.get_temp::<bool>(id)).unwrap_or(false)
}

/// The clickable header of one changed file: arrow, status, path, and the
/// added and removed line counts.
fn file_header(
    ui: &mut Ui,
    palette: &Palette,
    file: &FileEntry,
    open: bool,
    comments: usize,
) -> egui::Response {
    let background = ui.painter().add(egui::Shape::Noop);
    let inner = ui.horizontal(|ui| {
        ui.set_min_height(22.0);
        ui.add_space(4.0);
        let arrow = if open { "⏷" } else { "⏵" };
        ui.label(RichText::new(arrow).color(palette.text_secondary));
        let (letter, color) = match file.status.as_str() {
            "added" => ("A", palette.good),
            "removed" | "deleted" => ("D", palette.critical),
            "renamed" => ("R", palette.warning),
            "copied" => ("C", palette.warning),
            _ => ("M", palette.text_secondary),
        };
        ui.label(RichText::new(letter).monospace().strong().color(color))
            .on_hover_text(file.status.as_str());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(4.0);
            diff::change_squares(ui, file.additions, file.deletions);
            if comments > 0 {
                let noun = if comments == 1 { "comment" } else { "comments" };
                ui.label(
                    RichText::new(format!("{comments} {noun}"))
                        .small()
                        .color(palette.accent),
                );
            }
            ui.label(
                RichText::new(format!("−{}", file.deletions))
                    .monospace()
                    .color(palette.critical),
            );
            ui.label(
                RichText::new(format!("+{}", file.additions))
                    .monospace()
                    .color(palette.good),
            );
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let path = match file.previous {
                    Some(previous) => format!("{previous} → {}", file.path),
                    None => file.path.to_owned(),
                };
                ui.add(
                    egui::Label::new(RichText::new(&path).monospace().color(palette.text))
                        .truncate()
                        .selectable(false),
                )
                .on_hover_text(&path);
            });
        });
    });
    let response = inner.response.interact(Sense::click());
    let fill = if response.hovered() {
        palette.grid
    } else {
        palette.grid.gamma_multiply(0.5)
    };
    ui.painter().set(
        background,
        egui::Shape::rect_filled(response.rect, 4, fill),
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}
