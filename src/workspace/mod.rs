//! The main area of the window: terminals in panes that split like tmux.
//!
//! Ctrl+B enters action mode; the next key is a command for the workspace
//! instead of input for the program.

mod layout;
mod process;
mod set;
mod state;
mod suggest;
mod tiles;
mod windows;
mod work;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, CursorIcon, Event, Key, Label, Layout, Margin, Modifiers, Rect, RichText, Sense,
    Ui, UiBuilder, pos2, vec2,
};

use crate::github::PullRequest;
use crate::inkling::{self, Inkling};
use crate::slack::Pin as SlackPin;
use crate::terminal::{self, Launch, Session};
use crate::theme::Palette;
use crate::tracker::Recap;
use layout::{Direction, Divider, Node, PaneId, Toward};
use process::Resume;
use state::{SavedMenu, SavedPane, SavedState, SavedWindow};
use tiles::Tile;

pub use process::directory as process_directory;
pub use set::Workspaces;
pub use tiles::{MenuArea, placeholder};
pub use windows::{MAIN, viewport_id};

/// Width of the line between panes.
const DIVIDER: f32 = 1.0;
/// What Ctrl+B sends to a program when passed through.
const PREFIX_BYTE: u8 = 0x02;
/// How often the workspace is written to disk.
const SAVE_INTERVAL: Duration = Duration::from_secs(10);
/// How long a restored program is given to start before its absence is
/// taken to mean the user quit it.
const RESUME_GRACE: Duration = Duration::from_secs(60);
/// A terminal with no new output for this long is taken to have settled.
const STEADY_AFTER: Duration = Duration::from_secs(4);
/// The least time between two summaries of one terminal. A session that
/// keeps printing in short bursts would otherwise keep the model running.
const REVIEW_GAP: Duration = Duration::from_secs(30);
/// How much of a session the model is shown. More lines mean a slower
/// summary: the model reads roughly a hundred tokens a second.
const REVIEW_LINES: usize = 80;
/// A run of output at least this long counts as a task, as opposed to a
/// redraw or the echo of a short command.
const TASK_MIN: Duration = Duration::from_secs(3);
/// Output must outlast the user's last keystroke by this much to count as
/// the program's own work rather than an echo of typing.
const AFTER_INPUT: Duration = Duration::from_secs(2);
/// How much of a session is searched for the files it mentions.
const WORK_LINES: usize = 200;
/// How far back a session is searched for a pull request link.
const PULL_REQUEST_LINES: usize = 400;
const PULL_REQUEST_SCAN_INTERVAL: Duration = Duration::from_millis(350);
/// Height of the single row above each terminal.
const HEADER_ROW: f32 = 16.0;
/// Height of the row of suggestions above a coding agent.
const SUGGESTION_ROW: f32 = 18.0;
/// Height of a pane's whole header: the row and the space around it.
const PANE_HEADER: f32 = HEADER_ROW + 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Keys go to the program in the active pane.
    Normal,
    /// Ctrl+B was pressed; the next key is a workspace command.
    Action,
    /// Waiting for `y` to close the active pane.
    ConfirmClose,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Split(Direction),
    /// Turn the active pane and its neighbour between side by side and
    /// stacked.
    Rotate,
    Focus(Toward),
    FocusNext,
    Close,
    /// Ctrl+B twice: send one Ctrl+B to the program.
    SendPrefix,
}

struct Pane {
    id: PaneId,
    session: Session,
    /// The program this pane was restored with, and when. Until it is seen
    /// running, a save keeps it rather than recording an empty pane.
    restoring: Option<(Resume, Instant)>,
    review: Review,
    pull_requests: Vec<PullRequest>,
    slack_pins: Vec<SlackPin>,
    pull_request_scan: Option<(u64, Instant)>,
    /// Whether the terminal had keyboard focus last frame.
    had_focus: bool,
    /// What to send the agent next, when one runs here.
    suggest: suggest::Suggestions,
}

impl Pane {
    fn collect_pull_requests(&mut self) {
        let stamp = self.session.output_stamp();
        if self
            .pull_request_scan
            .is_some_and(|(seen, _)| seen == stamp)
        {
            return;
        }
        merge_pull_requests(
            &mut self.pull_requests,
            &self.session.recent_text(PULL_REQUEST_LINES),
        );
        self.pull_request_scan = Some((stamp, Instant::now()));
    }

    fn saved_pull_requests(&self) -> Vec<String> {
        let mut pull_requests = self.pull_requests.clone();
        if self
            .pull_request_scan
            .is_none_or(|(seen, _)| seen != self.session.output_stamp())
        {
            merge_pull_requests(
                &mut pull_requests,
                &self.session.recent_text(PULL_REQUEST_LINES),
            );
        }
        pull_requests.iter().map(PullRequest::url).collect()
    }
}

fn merge_pull_requests(linked: &mut Vec<PullRequest>, history: &str) {
    for pr in PullRequest::in_text(history) {
        // Keep the latest mention last, for the link in the pane header.
        if let Some(index) = linked.iter().position(|existing| existing == &pr) {
            linked.remove(index);
        }
        linked.push(pr);
    }
}

/// The Inkling summary of one session.
#[derive(Default)]
struct Review {
    /// What the session is about, as the model titled it.
    summary: Option<String>,
    /// The model saw the program asking the user something. Cleared when
    /// the user types into the pane.
    needs_input: bool,
    /// A task ended and the user has not come back to the pane since.
    finished: bool,
    /// The session's input stamp when the flags above were last reset.
    seen_input: u64,
    /// Why the latest attempt failed.
    error: Option<String>,
    /// A summary the model has been asked for and not yet delivered.
    pending: Option<Receiver<Result<inkling::Summary, String>>>,
    /// The session's output stamp when the terminal was last examined.
    examined: Option<u64>,
    /// Fingerprint of the text the latest request was about, so unchanged
    /// text is not summarized twice.
    reviewed: Option<u64>,
    /// When the latest summary was asked for.
    asked: Option<Instant>,
}

/// Everything a save needs from the live workspace. Working out what each
/// pane runs is left for a background thread.
struct Capture {
    active: PaneId,
    layout: Option<Node>,
    panes: Vec<CapturedPane>,
    menus: Vec<SavedMenu>,
    windows: Vec<SavedWindow>,
}

/// What a pane is running and where it has been working, for its header and
/// for views that follow the sessions around the code.
#[derive(Clone, Debug)]
pub struct WorkArea {
    pub pane: PaneId,
    /// The program and its project folder, such as `claude · CAMUX`.
    pub label: String,
    /// The folder the program runs in.
    pub root: PathBuf,
    /// The folder under `root` holding the file last worked on; `root`
    /// itself if none is known yet.
    pub folder: PathBuf,
    /// When the working folder or recorded edits last changed.
    pub since: Instant,
    /// What the session is doing, as the model last titled it. Filled in
    /// by [`Workspace::work_areas`].
    pub topic: Option<String>,
    /// Files the agent has changed, most recent first.
    pub files: Vec<PathBuf>,
    /// Where the agent's conversation is recorded, if found.
    pub transcript: Option<work::Transcript>,
}

impl WorkArea {
    /// The label, extended by the folder inside the project:
    /// `claude · CAMUX/src/workspace`.
    pub fn header(&self) -> String {
        match self.folder.strip_prefix(&self.root) {
            Ok(inside) if !inside.as_os_str().is_empty() => {
                format!("{}/{}", self.label, inside.display())
            }
            _ => self.label.clone(),
        }
    }
}

struct CapturedPane {
    id: PaneId,
    foreground: Option<u32>,
    /// Recent terminal text, searched for the files the program mentions.
    screen: String,
    /// Used if nothing resumable is found running.
    fallback: Option<Resume>,
    pull_requests: Vec<String>,
    slack_pins: Vec<SlackPin>,
}

/// What in a workspace wants the user's attention.
#[derive(Clone, Copy, Default)]
pub struct Attention {
    pub finished: bool,
    pub needs_input: bool,
}

/// The start time distinguishes a restarted terminal from its predecessor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionKey(PaneId, Instant);

pub struct GitHubSession {
    pub key: SessionKey,
    pub label: String,
    pub pid: Option<u32>,
    pub pull_requests: Vec<PullRequest>,
}

impl Capture {
    /// Works out what each pane is running. Where each has been working is
    /// written to `areas` along the way.
    fn resolve(
        self,
        claude_sessions: &Path,
        areas: &Mutex<HashMap<PaneId, WorkArea>>,
    ) -> SavedState {
        let panes =
            self.panes
                .into_iter()
                .map(|pane| {
                    let foreground = pane
                        .foreground
                        .and_then(|pid| process::inspect(pid, claude_sessions))
                        .unwrap_or_default();
                    let area = foreground.label().zip(foreground.directory.clone()).map(
                        |(label, root)| {
                            let agent = match &foreground.resume {
                                Some(Resume::Claude { session }) => {
                                    Some(work::Agent::Claude { session })
                                }
                                Some(Resume::Codex { session }) => Some(work::Agent::Codex {
                                    session: session.as_deref(),
                                }),
                                None => None,
                            };
                            // Claude Code keeps transcripts beside its session records.
                            let projects = claude_sessions.with_file_name("projects");
                            let codex = std::env::home_dir()
                                .unwrap_or_default()
                                .join(".codex/sessions");
                            let logs = work::Logs {
                                claude_projects: &projects,
                                codex_sessions: &codex,
                            };
                            let files = agent
                                .as_ref()
                                .map(|agent| work::edited_files(agent, &root, &logs))
                                .unwrap_or_default();
                            let transcript = agent
                                .as_ref()
                                .and_then(|agent| work::transcript(agent, &root, &logs));
                            let folder = work::latest_folder(&root, &files, &pane.screen)
                                .unwrap_or_else(|| root.clone());
                            (label, root, folder, files, transcript)
                        },
                    );
                    let mut areas = areas.lock().unwrap();
                    match area {
                        Some((label, root, folder, files, transcript)) => {
                            // Keep the last activity time when nothing has changed.
                            let since = areas
                                .get(&pane.id)
                                .filter(|known| known.folder == folder && known.files == files)
                                .map_or_else(Instant::now, |known| known.since);
                            areas.insert(
                                pane.id,
                                WorkArea {
                                    pane: pane.id,
                                    label,
                                    root,
                                    folder,
                                    since,
                                    topic: None,
                                    files,
                                    transcript,
                                },
                            );
                        }
                        None => {
                            areas.remove(&pane.id);
                        }
                    }
                    drop(areas);
                    SavedPane {
                        id: pane.id,
                        directory: foreground.directory,
                        resume: foreground.resume.or(pane.fallback),
                        pull_requests: pane.pull_requests,
                        slack_pins: pane.slack_pins,
                    }
                })
                .collect();
        SavedState::new(self.active, self.layout, panes)
            .with_menus(self.menus)
            .with_windows(self.windows)
    }
}

pub struct Workspace {
    /// What every new pane runs.
    launch: Launch,
    panes: Vec<Pane>,
    layout: Option<Node>,
    /// The pane that has, or last had, keyboard focus.
    active: PaneId,
    mode: Mode,
    next_id: u32,
    /// Why the last attempt to start a program failed.
    error: Option<String>,
    /// Where the workspace is saved. `None` turns saving and restoring off.
    state_file: Option<PathBuf>,
    /// Where Claude Code records its running sessions.
    claude_sessions: PathBuf,
    next_save: Instant,
    /// The background save, joined before a synchronous write.
    saving: RefCell<Option<JoinHandle<()>>>,
    /// The model that writes the reviews. `None` leaves reviews off.
    inkling: Option<Inkling>,
    /// What each pane is running and where it has been working. Refreshed
    /// by every save.
    areas: Arc<Mutex<HashMap<PaneId, WorkArea>>>,
    /// New summaries, waiting to be collected for the tracker.
    recaps: Vec<Recap>,
    /// The menus placed among the terminals, showing or closed.
    tiles: Vec<Tile>,
    /// Windows besides the main one.
    windows: Vec<windows::Window>,
    /// What each window showed last frame.
    frames: HashMap<u32, windows::Frame>,
    /// The windows drawn this frame so far.
    drawn: HashSet<u32>,
    /// The window that should have the keyboard, after it moved there.
    raise: Option<u32>,
    /// The menu the selection is in, when it is not in a terminal.
    selected_menu: Option<crate::app::Menu>,
    /// The terminal or menu being dragged to a new place.
    drag: Option<windows::Drag>,
    /// A pull request clicked in a pane's header, for the GitHub menu.
    opened_pull_request: Option<PullRequest>,
}

impl Workspace {
    /// An empty workspace whose panes will run `launch`. With a `state_file`
    /// the workspace is saved there and rebuilt from it by [`Self::start`].
    /// With `inkling`, each terminal is summarized once it settles.
    pub fn new(launch: Launch, state_file: Option<PathBuf>, inkling: Option<Inkling>) -> Self {
        let claude_sessions = std::env::home_dir()
            .unwrap_or_default()
            .join(".claude")
            .join("sessions");
        Self {
            areas: Arc::default(),
            inkling,
            recaps: Vec::new(),
            tiles: Vec::new(),
            windows: Vec::new(),
            frames: HashMap::new(),
            drawn: HashSet::new(),
            raise: None,
            selected_menu: None,
            drag: None,
            opened_pull_request: None,
            state_file,
            claude_sessions,
            next_save: Instant::now() + SAVE_INTERVAL,
            saving: RefCell::default(),
            launch,
            panes: Vec::new(),
            layout: None,
            active: 0,
            mode: Mode::Normal,
            next_id: 1,
            error: None,
        }
    }

    /// Makes this workspace's pane ids start at `id`, so that they differ
    /// from those of every other workspace.
    pub fn with_first_id(mut self, id: u32) -> Self {
        self.next_id = id;
        self
    }

    /// Rebuilds the saved workspace if there is one; otherwise opens a
    /// single pane.
    pub fn start(&mut self, ctx: &egui::Context) {
        if self.restore(ctx) {
            return;
        }
        if let Some(id) = self.spawn_pane(ctx) {
            self.place(id);
            self.active = id;
        }
    }

    /// Recreates the saved panes: same layout, each shell in its directory,
    /// and the program that was running typed back in. Returns false if
    /// there was nothing usable to restore.
    fn restore(&mut self, ctx: &egui::Context) -> bool {
        let Some(saved) = self.state_file.as_deref().and_then(state::load) else {
            return false;
        };
        // Items that could not be brought back, to take out of the layouts.
        let mut lost = Vec::new();
        self.tiles.clear();
        for saved in saved.menus {
            match crate::app::Menu::from_key(&saved.menu) {
                Some(menu) => self.tiles.push(Tile {
                    id: saved.id,
                    menu,
                    hidden: saved.hidden,
                }),
                // A menu this build does not have.
                None => lost.push(saved.id),
            }
        }
        for pane in saved.panes {
            let directory = pane.directory.filter(|directory| directory.is_dir());
            // Resuming in the wrong directory would not find the conversation.
            let resume = pane.resume.filter(|_| directory.is_some());
            let launch = Launch {
                working_directory: directory.or_else(|| self.launch.working_directory.clone()),
                ..self.launch.clone()
            };
            match Session::spawn(ctx, &launch) {
                Ok(session) => {
                    if let Some(resume) = &resume {
                        session.write(format!("{}\r", resume.command()).into_bytes());
                    }
                    self.panes.push(Pane {
                        id: pane.id,
                        session,
                        restoring: resume.map(|resume| (resume, Instant::now())),
                        review: Review::default(),
                        pull_requests: pane
                            .pull_requests
                            .iter()
                            .filter_map(|url| PullRequest::in_text(url).next())
                            .collect(),
                        slack_pins: pane.slack_pins,
                        pull_request_scan: None,
                        had_focus: false,
                        suggest: suggest::Suggestions::default(),
                    });
                }
                Err(error) => {
                    self.error = Some(error.to_string());
                    lost.push(pane.id);
                }
            }
        }
        if self.panes.is_empty() {
            self.tiles.clear();
            return false;
        }
        let strip = |layout: Option<Node>| {
            lost.iter()
                .fold(layout, |layout, id| layout.and_then(|layout| layout.without(*id)))
        };
        self.layout = strip(saved.layout);
        self.windows = saved
            .windows
            .into_iter()
            .filter_map(|saved| {
                Some(windows::Window {
                    key: saved.key,
                    layout: Some(strip(Some(saved.layout))?),
                    frame: saved.frame.map(|[x, y, width, height]| {
                        Rect::from_min_size(pos2(x, y), vec2(width, height))
                    }),
                    opened: None,
                })
            })
            .collect();

        self.next_id = self
            .all_layouts()
            .map(Node::max_id)
            .chain(self.windows.iter().map(|window| window.key))
            .max()
            .unwrap_or(0)
            .max(self.next_id.saturating_sub(1))
            + 1;
        if self.layout.is_none() {
            self.set_layout(MAIN, None);
        }
        let order = self.terminal_order();
        self.active = if order.contains(&saved.active) {
            saved.active
        } else {
            order[0]
        };
        // Every new session asks for the keyboard; only the active one gets it.
        for pane in &mut self.panes {
            if pane.id != self.active {
                pane.session.cancel_focus();
            }
        }
        true
    }

    /// Writes the workspace to disk now. For when the app is about to quit.
    pub fn save_now(&self) {
        if let Some(save) = self.saving.borrow_mut().take() {
            let _ = save.join();
        }
        if let (Some(path), Some(capture)) = (&self.state_file, self.capture()) {
            let _ = state::save(path, &capture.resolve(&self.claude_sessions, &self.areas));
        }
    }

    /// Takes the workspace off screen or brings it back. Its programs keep
    /// running either way.
    pub fn set_hidden(&mut self, hidden: bool) {
        for pane in &mut self.panes {
            pane.session.set_hidden(hidden);
            // Coming back to a pane counts as selecting it again.
            pane.had_focus = false;
        }
        if hidden {
            self.mode = Mode::Normal;
            self.drag = None;
            self.forget_opened_windows();
        } else {
            self.take_keyboard();
        }
    }

    /// Moves the keyboard to the next pane, or the previous one, wrapping at
    /// the ends. Panes are taken left to right; those in the same column,
    /// top to bottom.
    pub fn cycle_pane(&mut self, forward: bool) {
        let order = self.visiting_order();
        let Some(position) = order.iter().position(|id| *id == self.active) else {
            return;
        };
        let step = if forward { 1 } else { order.len() - 1 };
        self.focus(order[(position + step) % order.len()]);
        self.mode = Mode::Normal;
        self.save_soon();
    }

    /// Panes running a coding agent, with the folder each runs in and its
    /// conversation.
    fn agent_roots(&self) -> HashMap<PaneId, suggest::Agent> {
        self.areas
            .lock()
            .unwrap()
            .values()
            .filter(|area| area.label.starts_with("claude") || area.label.starts_with("codex"))
            .map(|area| {
                let agent = suggest::Agent {
                    root: area.root.clone(),
                    transcript: area.transcript.clone(),
                };
                (area.pane, agent)
            })
            .collect()
    }

    /// Cmd+W, Cmd+E or Cmd+R: sends the active session's suggestion in that
    /// place. Not while a menu has the selection, where the keys could be
    /// meant for it.
    pub fn use_suggestion(&mut self, index: usize) {
        if self.selected_menu.is_none() {
            self.send_suggestion(self.active, index);
        }
    }

    /// Types suggestion `index` into pane `id` and sends it.
    fn send_suggestion(&mut self, id: PaneId, index: usize) {
        let Some(pane) = self.pane_mut(id) else {
            return;
        };
        let Some(text) = pane.suggest.list.get(index).cloned() else {
            return;
        };
        pane.session.paste(&text);
        pane.session.write(&b"\r"[..]);
        pane.session.note_interaction();
        self.focus(id);
    }

    /// Gives the keyboard back to the active pane.
    pub fn take_keyboard(&mut self) {
        self.focus(self.active);
    }

    /// Handles what the terminals reported while the workspace is off
    /// screen; drawing does this for the one that is showing.
    pub fn poll_hidden(&mut self, ctx: &egui::Context, palette: &Palette) {
        for pane in &mut self.panes {
            pane.session.poll(ctx, palette);
        }
    }

    /// Whether any session finished a task the user has not looked at, and
    /// whether any is waiting for an answer.
    pub fn attention(&self) -> Attention {
        Attention {
            finished: self.panes.iter().any(|pane| pane.review.finished),
            needs_input: self.panes.iter().any(|pane| pane.review.needs_input),
        }
    }

    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    /// Background upkeep: saving and reviews. Call from the app's logic
    /// step, which runs even while the window is hidden; drawing does not.
    pub fn tick(&mut self, ctx: &egui::Context) {
        for pane in &mut self.panes {
            if let Some((seen, scanned)) = pane.pull_request_scan {
                if pane.session.output_stamp() == seen {
                    continue;
                }
                if let Some(wait) = PULL_REQUEST_SCAN_INTERVAL.checked_sub(scanned.elapsed()) {
                    ctx.request_repaint_after(wait);
                    continue;
                }
            }
            pane.collect_pull_requests();
        }
        self.autosave(ctx);
        self.review_settled_panes(ctx);
    }

    /// Collects finished summaries and asks for a new one for each terminal
    /// that has settled with text the model has not seen.
    fn review_settled_panes(&mut self, ctx: &egui::Context) {
        let Some(inkling) = &self.inkling else {
            return;
        };
        // How soon the next terminal could settle.
        let mut wake: Option<Duration> = None;
        let agents = self.agent_roots();

        for pane in &mut self.panes {
            if pane.suggest.poll() {
                ctx.request_repaint();
            }
            let review = &mut pane.review;
            // Typing or clicking in the pane answers both flags. The
            // suggestions stay until new ones replace them.
            let input = pane.session.input_stamp();
            if input != review.seen_input {
                review.seen_input = input;
                review.finished = false;
                review.needs_input = false;
            }
            if let Some(answer) = &review.pending {
                match answer.try_recv() {
                    Ok(Ok(summary)) => {
                        if review.summary.as_ref() != Some(&summary.topic) {
                            self.recaps.push(Recap {
                                pane: pane.id,
                                pid: pane.session.foreground_pid(),
                                title: pane.session.title().to_owned(),
                                summary: summary.topic.clone(),
                            });
                        }
                        review.summary = Some(summary.topic);
                        review.needs_input = summary.needs_input;
                        review.error = None;
                    }
                    Ok(Err(error)) => review.error = Some(error),
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => {}
                }
                review.pending = None;
            }
            if pane.session.exit().is_some() {
                continue;
            }

            let stamp = pane.session.output_stamp();
            if review.examined == Some(stamp) {
                continue;
            }
            let idle = pane.session.idle_for();
            let since_asked = review.asked.map_or(REVIEW_GAP, |asked| asked.elapsed());
            if idle < STEADY_AFTER || since_asked < REVIEW_GAP {
                let remaining = STEADY_AFTER
                    .saturating_sub(idle)
                    .max(REVIEW_GAP.saturating_sub(since_asked));
                wake = Some(wake.map_or(remaining, |wake| wake.min(remaining)));
                continue;
            }
            review.examined = Some(stamp);

            // A long run of output that carried on after the user's last
            // keystroke was a task, and it has just ended. Panes the user has
            // never touched (freshly restored ones) are left alone.
            let (burst_start, burst_end) = pane.session.last_burst();
            let lasted = burst_end.saturating_sub(burst_start);
            let since_input = burst_end.saturating_sub(input);
            if input > 0
                && lasted >= TASK_MIN.as_millis() as u64
                && since_input >= AFTER_INPUT.as_millis() as u64
            {
                review.finished = true;
            }
            let text = pane.session.recent_text(REVIEW_LINES);
            if !is_worth_reviewing(&text) {
                continue;
            }
            let mut hasher = DefaultHasher::new();
            text.hash(&mut hasher);
            let fingerprint = hasher.finish();
            if review.reviewed != Some(fingerprint) {
                review.reviewed = Some(fingerprint);
                review.asked = Some(Instant::now());
                if let Some(agent) = agents.get(&pane.id) {
                    pane.suggest.request(inkling, &text, agent);
                }
                review.pending = Some(inkling.summarize(text));
            }
        }

        if let Some(wake) = wake {
            ctx.request_repaint_after(wake + Duration::from_millis(50));
        }
    }

    /// Summaries written since the last call.
    /// The pull request last clicked in a pane's header, once.
    pub fn take_opened_pull_request(&mut self) -> Option<PullRequest> {
        self.opened_pull_request.take()
    }

    pub fn take_recaps(&mut self) -> Vec<Recap> {
        std::mem::take(&mut self.recaps)
    }

    /// The process in the foreground of the active pane.
    /// Where each session has been working, in layout order. The active
    /// pane is given separately, to break ties between equally recent moves.
    pub fn work_areas(&self) -> (Vec<WorkArea>, PaneId) {
        let areas = self.areas.lock().unwrap();
        let order = self.terminal_order();
        let listed = order
            .iter()
            .filter_map(|id| {
                let mut area = areas.get(id).cloned()?;
                area.topic = self
                    .panes
                    .iter()
                    .find(|pane| pane.id == *id)
                    .and_then(|pane| pane.review.summary.clone());
                Some(area)
            })
            .collect();
        (listed, self.active)
    }

    pub fn github_sessions(&self) -> Vec<GitHubSession> {
        let areas = self.areas.lock().unwrap();
        let order = self.terminal_order();
        order
            .into_iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let pane = self.panes.iter().find(|pane| pane.id == id)?;
                let title = pane
                    .review
                    .summary
                    .as_deref()
                    .or_else(|| areas.get(&id).map(|area| area.label.as_str()))
                    .unwrap_or_else(|| pane.session.title());
                Some(GitHubSession {
                    key: SessionKey(id, pane.session.started_at()),
                    label: format!("Session {} · {title}", index + 1),
                    pid: pane.session.foreground_pid(),
                    pull_requests: pane.pull_requests.clone(),
                })
            })
            .collect()
    }

    pub fn link_pull_request(&mut self, key: SessionKey, pr: PullRequest) {
        if let Some(pane) = self.pane_mut(key.0)
            && pane.session.started_at() == key.1
            && !pane.pull_requests.contains(&pr)
        {
            pane.pull_requests.push(pr);
        }
    }

    pub fn active_slack_session(&self) -> Option<(SessionKey, &[SlackPin])> {
        let pane = self.panes.iter().find(|pane| pane.id == self.active)?;
        Some((
            SessionKey(pane.id, pane.session.started_at()),
            &pane.slack_pins,
        ))
    }

    pub fn toggle_slack_pin(&mut self, pin: SlackPin) {
        let Some(pane) = self.pane_mut(self.active) else {
            return;
        };
        if let Some(index) = pane.slack_pins.iter().position(|saved| saved == &pin) {
            pane.slack_pins.remove(index);
        } else {
            pane.slack_pins.insert(0, pin);
        }
        self.save_soon();
    }

    /// The pane that has, or last had, the keyboard.
    pub fn active_pane(&self) -> Option<PaneId> {
        self.panes
            .iter()
            .any(|pane| pane.id == self.active)
            .then_some(self.active)
    }

    pub fn active_foreground_pid(&self) -> Option<u32> {
        self.panes
            .iter()
            .find(|pane| pane.id == self.active)
            .and_then(|pane| pane.session.foreground_pid())
    }

    /// The directory of the program currently running in the active terminal.
    pub fn active_directory(&self) -> Option<PathBuf> {
        self.active_foreground_pid()
            .and_then(|pid| process::inspect(pid, &self.claude_sessions))
            .and_then(|foreground| foreground.directory)
    }

    /// Saves in the background when a save is due, and asks to be called
    /// again in time for the next one.
    fn autosave(&mut self, ctx: &egui::Context) {
        let Some(path) = self.state_file.clone() else {
            return;
        };
        let now = Instant::now();
        if now >= self.next_save {
            self.next_save = now + SAVE_INTERVAL;
            // Skip this round if the previous save is still running.
            if self
                .saving
                .get_mut()
                .as_ref()
                .is_none_or(JoinHandle::is_finished)
                && let Some(capture) = self.capture()
            {
                let claude_sessions = self.claude_sessions.clone();
                let areas = Arc::clone(&self.areas);
                *self.saving.get_mut() = Some(std::thread::spawn(move || {
                    let state = capture.resolve(&claude_sessions, &areas);
                    let _ = state::save(&path, &state);
                }));
            }
        }
        ctx.request_repaint_after(self.next_save.saturating_duration_since(now));
    }

    /// The live workspace as a save would see it, or `None` with no panes
    /// open (the last saved state is then left alone).
    fn capture(&self) -> Option<Capture> {
        if self.panes.is_empty() {
            return None;
        }
        let mut layout = self.layout.clone();
        // An empty place is not worth keeping.
        while let Some(vacant) = layout.as_ref().and_then(|layout| self.vacant_in(layout)) {
            layout = layout.and_then(|layout| layout.without(vacant));
        }
        let windows = self
            .windows
            .iter()
            .filter_map(|window| {
                Some(SavedWindow {
                    key: window.key,
                    layout: window.layout.clone()?,
                    frame: window
                        .frame
                        .map(|rect| [rect.left(), rect.top(), rect.width(), rect.height()]),
                })
            })
            .collect();
        let panes = self
            .panes
            .iter()
            .map(|pane| CapturedPane {
                id: pane.id,
                foreground: pane.session.foreground_pid(),
                screen: pane.session.recent_text(WORK_LINES),
                pull_requests: pane.saved_pull_requests(),
                slack_pins: pane.slack_pins.clone(),
                fallback: pane
                    .restoring
                    .as_ref()
                    .filter(|(_, since)| since.elapsed() < RESUME_GRACE)
                    .map(|(resume, _)| resume.clone()),
            })
            .collect();
        Some(Capture {
            active: self.active,
            layout,
            panes,
            menus: self.saved_menus(),
            windows,
        })
    }

    /// Brings the next save forward, after a change worth keeping.
    fn save_soon(&mut self) {
        self.next_save = Instant::now();
    }

    /// What the keys do right now, when that differs from typing into the
    /// program.
    pub fn mode_hint(&self) -> Option<&'static str> {
        match self.mode {
            Mode::Normal => None,
            Mode::Action => Some(
                "Action:   \"  split down     %  split right     Space  rotate     arrows  move     o  next     x  close     Esc  cancel",
            ),
            Mode::ConfirmClose => Some("Close this terminal?   y  yes     any other key  no"),
        }
    }

    /// Draws the main window's terminals and the frames of the menus placed
    /// among them. Returns where each menu's content goes, for the caller to
    /// fill in.
    pub fn ui(&mut self, ui: &mut Ui) -> Vec<MenuArea> {
        self.ui_window(ui, MAIN)
    }

    /// As [`Self::ui`], for any window.
    pub fn ui_window(&mut self, ui: &mut Ui, window: u32) -> Vec<MenuArea> {
        for command in self.read_commands(ui.ctx()) {
            self.apply(command, ui.ctx());
            self.save_soon();
        }
        if window == MAIN {
            self.close_ended_panes();
            self.keep_a_place_for_a_terminal();
        }

        let Some(layout) = self.layout_of(window) else {
            if window == MAIN {
                self.empty_state(ui, false);
            }
            return Vec::new();
        };

        let area = ui.available_rect_before_wrap();
        ui.allocate_rect(area, Sense::hover());
        let tiles = &self.tiles;
        let (rects, dividers) = layout.arrange_shown(area, DIVIDER, &|id| {
            !tiles.iter().any(|tile| tile.id == id && tile.hidden)
        });
        // The mark says where the selection is: worth showing once there is
        // more than one place it could be.
        let marked = self.selected_menu.is_none() && self.visible_item_count() > 1;
        // Only the window with the keyboard decides which pane is active;
        // a pane keeps focus within its own window when another has it.
        let window_focused = ui.input(|input| input.focused);
        let model_loading = self
            .inkling
            .as_ref()
            .is_some_and(|inkling| inkling.status().state == inkling::State::Loading);

        let mut restart = None;
        let mut used_suggestion = None;
        let agents = self.agent_roots();
        let mut areas = Vec::new();
        let mut handles = Vec::new();
        let mut terminal_rects = Vec::new();
        let mut tile_rects = Vec::new();
        let mut closed_menu = None;
        for &(id, rect) in &rects {
            let menu = self.tiles.iter().find(|tile| tile.id == id);
            if let Some(menu) = menu.map(|tile| tile.menu) {
                let selected = self.selected_menu == Some(menu);
                let frame = tiles::menu_frame(ui, id, menu, rect, selected);
                handles.push((id, frame.handle));
                if frame.close {
                    closed_menu = Some(menu);
                }
                if let Some(rect) = frame.body {
                    areas.push(MenuArea { menu, rect });
                }
                tile_rects.push((menu, rect));
                continue;
            }
            let builder = UiBuilder::new()
                .max_rect(rect)
                .id_salt(("pane", id))
                .layout(Layout::top_down(Align::Min));
            if !self.is_terminal(id) {
                // An empty place, where a session can be started.
                let mut place = ui.new_child(builder);
                place.set_clip_rect(rect.intersect(ui.clip_rect()));
                self.empty_state(&mut place, true);
                continue;
            }
            // What the pane is dragged by: its header. Under the header's own
            // widgets, so those still get their clicks.
            let grip = Rect::from_min_size(
                rect.min,
                vec2(rect.width(), PANE_HEADER.min(rect.height())),
            );
            let handle = ui.interact(
                grip,
                ui.scope_id().with(("grip", id)),
                Sense::click_and_drag(),
            );
            if handle.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::Grab);
            }
            handles.push((id, handle));
            terminal_rects.push((id, rect));
            let Some(pane) = self.panes.iter_mut().find(|pane| pane.id == id) else {
                continue;
            };
            let mut pane_ui = ui.new_child(builder);
            pane_ui.set_clip_rect(rect.intersect(ui.clip_rect()));

            let highlighted = marked && self.active == id;
            let agent = agents.contains_key(&id);
            let shown = show_pane(&mut pane_ui, pane, highlighted, model_loading, agent);
            if let Some(index) = shown.used_suggestion {
                used_suggestion = Some((id, index));
            }
            // Selecting a pane is enough to acknowledge that its task ended.
            if shown.focused && !pane.had_focus {
                pane.review.finished = false;
            }
            pane.had_focus = shown.focused;
            if shown.focused && window_focused {
                self.active = id;
            }
            if shown.restart {
                restart = Some(id);
            }
            if let Some(pr) = shown.opened_pull_request {
                self.opened_pull_request = Some(pr);
            }
        }
        if let Some((id, index)) = used_suggestion {
            self.send_suggestion(id, index);
        }
        // After the panes, so a divider wins the pointer where it overlaps one.
        self.show_dividers(ui, &dividers);
        let (pointer, button_down, screen) = ui.input(|input| {
            (
                input.pointer.latest_pos(),
                input.pointer.any_down(),
                input.viewport().inner_rect,
            )
        });
        self.record_frame(
            ui,
            window,
            windows::Frame {
                screen,
                area,
                items: rects,
                terminals: terminal_rects,
                menus: tile_rects,
                pointer,
                button_down,
            },
        );

        if let Some(id) = restart {
            self.restart(id, ui.ctx());
        }
        if let Some(menu) = closed_menu {
            self.hide_menu(menu);
        }
        self.note_handles(window, &handles);
        self.paint_drag(ui, window);
        if self.drag.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        areas
    }

    /// Takes the keys meant for the workspace out of this frame's input and
    /// returns the commands they spell.
    fn read_commands(&mut self, ctx: &egui::Context) -> Vec<Command> {
        let mut commands = Vec::new();
        let mut mode = self.mode;
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                let step = step(mode, event);
                mode = step.mode;
                commands.extend(step.command);
                step.pass_on
            });
        });
        self.mode = mode;
        commands
    }

    fn apply(&mut self, command: Command, ctx: &egui::Context) {
        match command {
            Command::Split(direction) => self.split(direction, ctx),
            Command::Rotate => {
                let active = self.active;
                if let Some(window) = self.window_of(active)
                    && let Some(layout) = self.layout_of_mut(window)
                {
                    layout.rotate_around(active);
                }
            }
            Command::Focus(toward) => {
                let rects = self.terminal_rects_near(self.active);
                if let Some(id) = layout::neighbor(&rects, self.active, toward) {
                    self.focus(id);
                }
            }
            Command::FocusNext => {
                let order = self.terminal_order();
                if let Some(position) = order.iter().position(|&id| id == self.active) {
                    self.focus(order[(position + 1) % order.len()]);
                }
            }
            Command::Close => self.close(self.active),
            Command::SendPrefix => {
                if let Some(pane) = self.pane_mut(self.active) {
                    pane.session.write(vec![PREFIX_BYTE]);
                }
            }
        }
    }

    /// Splits the active pane and moves to the new one.
    fn split(&mut self, direction: Direction, ctx: &egui::Context) {
        let Some(id) = self.spawn_pane(ctx) else {
            return;
        };
        let split = self.take_id();
        let target = self.active;
        let window = self.window_of(target).unwrap_or(MAIN);
        let placed = self
            .layout_of_mut(window)
            .is_some_and(|layout| layout.split(target, id, split, direction));
        if !placed {
            // No terminal to split: the new pane takes the empty place.
            self.place(id);
        }
        self.active = id;
    }

    /// Starts the program in a new pane that is not yet part of the layout.
    fn spawn_pane(&mut self, ctx: &egui::Context) -> Option<PaneId> {
        match Session::spawn(ctx, &self.launch) {
            Ok(session) => {
                let id = self.take_id();
                self.panes.push(Pane {
                    id,
                    session,
                    restoring: None,
                    review: Review::default(),
                    pull_requests: Vec::new(),
                    slack_pins: Vec::new(),
                    pull_request_scan: None,
                    had_focus: false,
                    suggest: suggest::Suggestions::default(),
                });
                self.error = None;
                Some(id)
            }
            Err(error) => {
                self.error = Some(error.to_string());
                None
            }
        }
    }

    fn restart(&mut self, id: PaneId, ctx: &egui::Context) {
        match Session::spawn(ctx, &self.launch) {
            Ok(session) => {
                if let Some(pane) = self.pane_mut(id) {
                    pane.session = session;
                    pane.restoring = None;
                    pane.review = Review::default();
                    pane.pull_requests.clear();
                    pane.pull_request_scan = None;
                }
                self.error = None;
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    /// Closes a pane, ending its program, and moves focus to a remaining one.
    fn close(&mut self, id: PaneId) {
        let order = self.terminal_order();
        self.panes.retain(|pane| pane.id != id);
        // With no terminal left, an empty place is kept for the next one.
        self.remove_item(id);
        self.keep_a_place_for_a_terminal();

        if self.active == id {
            let position = order.iter().position(|&pane| pane == id).unwrap_or(0);
            let remaining: Vec<PaneId> = order.into_iter().filter(|&pane| pane != id).collect();
            // Prefer the pane before the closed one.
            if let Some(&next) = remaining
                .get(position.saturating_sub(1))
                .or(remaining.first())
            {
                self.focus(next);
            }
        }
    }

    /// A pane whose program has ended closes, as in tmux. The last pane stays
    /// so its output can be read and the program restarted.
    fn close_ended_panes(&mut self) {
        while self.panes.len() > 1 {
            let ended = self
                .panes
                .iter()
                .find(|pane| pane.session.exit().is_some())
                .map(|pane| pane.id);
            match ended {
                Some(id) => {
                    self.close(id);
                    self.save_soon();
                }
                None => break,
            }
        }
    }

    fn focus(&mut self, id: PaneId) {
        if let Some(pane) = self.pane_mut(id) {
            pane.session.focus();
            self.active = id;
            self.raise = self.window_of(id);
        }
    }

    fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|pane| pane.id == id)
    }

    fn take_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn show_dividers(&mut self, ui: &Ui, dividers: &[Divider]) {
        let palette = Palette::for_ui(ui);
        for divider in dividers {
            // Wider than the line so it is easy to grab.
            let grab = divider.rect.expand(3.0);
            let id = ui.scope_id().with(("divider", divider.split));
            let response = ui.interact(grab, id, Sense::drag());
            if response.hovered() || response.dragged() {
                ui.ctx().set_cursor_icon(match divider.direction {
                    Direction::Right => CursorIcon::ResizeHorizontal,
                    Direction::Down => CursorIcon::ResizeVertical,
                });
            }
            if response.dragged()
                && let Some(pointer) = response.interact_pointer_pos()
            {
                let area = divider.area;
                let ratio = match divider.direction {
                    Direction::Right => (pointer.x - area.left()) / area.width(),
                    Direction::Down => (pointer.y - area.top()) / area.height(),
                };
                // Split ids are unique across windows.
                for layout in self.all_layouts_mut() {
                    layout.set_ratio(divider.split, ratio);
                }
            }
            if response.drag_stopped() {
                self.save_soon();
            }
            ui.painter().rect_filled(divider.rect, 0, palette.baseline);
        }
    }

    /// What shows where there is no terminal. `vacant` is an empty place in
    /// a layout; otherwise nothing has been started at all.
    fn empty_state(&mut self, ui: &mut Ui, vacant: bool) {
        let palette = Palette::for_ui(ui);
        let mut start = false;
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() / 2.0 - 24.0);
            let message = match &self.error {
                Some(error) => format!("The session could not start: {error}"),
                None => "No session".to_owned(),
            };
            ui.label(RichText::new(message).color(palette.text_secondary));
            start = ui.button("New session").clicked();
        });
        if start {
            if vacant {
                if let Some(id) = self.spawn_pane(ui.ctx()) {
                    self.place(id);
                    self.focus(id);
                }
            } else {
                self.start(ui.ctx());
            }
        }
    }
}

#[cfg(test)]
impl Workspace {
    /// Sessions in layout order.
    pub fn sessions(&self) -> Vec<&Session> {
        let order = self.layout.as_ref().map(Node::panes).unwrap_or_default();
        order
            .iter()
            .filter_map(|id| self.panes.iter().find(|pane| pane.id == *id))
            .map(|pane| &pane.session)
            .collect()
    }

    pub fn active_session(&self) -> Option<&Session> {
        self.panes
            .iter()
            .find(|pane| pane.id == self.active)
            .map(|pane| &pane.session)
    }

    /// Position of the active pane in layout order.
    pub fn active_index(&self) -> Option<usize> {
        let order = self.layout.as_ref().map(Node::panes).unwrap_or_default();
        order.iter().position(|&id| id == self.active)
    }

    /// Fills in pane `index`'s review strip, to render it without a model.
    pub fn preview_review(&mut self, index: usize, topic: &str, finished: bool, needs_input: bool) {
        let order = self.layout.as_ref().map(Node::panes).unwrap_or_default();
        let Some(pane) = self.panes.iter_mut().find(|pane| pane.id == order[index]) else {
            return;
        };
        pane.review.summary = Some(topic.to_owned());
        pane.review.finished = finished;
        pane.review.needs_input = needs_input;
        pane.collect_pull_requests();
    }

    /// Each pane's summary and error, in layout order.
    pub fn reviews(&self) -> Vec<(Option<String>, Option<String>)> {
        let order = self.layout.as_ref().map(Node::panes).unwrap_or_default();
        order
            .iter()
            .filter_map(|id| self.panes.iter().find(|pane| pane.id == *id))
            .map(|pane| (pane.review.summary.clone(), pane.review.error.clone()))
            .collect()
    }

    pub fn is_stacked(&self) -> bool {
        matches!(
            self.layout,
            Some(Node::Split {
                direction: Direction::Down,
                ..
            })
        )
    }
}

struct Step {
    mode: Mode,
    command: Option<Command>,
    /// Whether the event still goes to the rest of the app.
    pass_on: bool,
}

/// How one input event moves the workspace between modes.
fn step(mode: Mode, event: &Event) -> Step {
    let swallow = |mode, command| Step {
        mode,
        command,
        pass_on: false,
    };
    let pass = Step {
        mode,
        command: None,
        pass_on: true,
    };

    match (mode, event) {
        (
            Mode::Normal,
            Event::Key {
                key: Key::B,
                pressed: true,
                modifiers,
                ..
            },
        ) if modifiers.ctrl && !modifiers.command => swallow(Mode::Action, None),
        (Mode::Normal, _) => pass,

        // Outside normal mode every key and character is for the workspace.
        (_, Event::Key { pressed: false, .. }) => swallow(mode, None),

        (Mode::Action, Event::Text(text)) => match text.as_str() {
            "\"" => swallow(Mode::Normal, Some(Command::Split(Direction::Down))),
            "%" => swallow(Mode::Normal, Some(Command::Split(Direction::Right))),
            " " => swallow(Mode::Normal, Some(Command::Rotate)),
            "o" => swallow(Mode::Normal, Some(Command::FocusNext)),
            "x" => swallow(Mode::ConfirmClose, None),
            _ => swallow(Mode::Normal, None),
        },
        (
            Mode::Action,
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            },
        ) => match key {
            Key::ArrowLeft => swallow(Mode::Normal, Some(Command::Focus(Toward::Left))),
            Key::ArrowRight => swallow(Mode::Normal, Some(Command::Focus(Toward::Right))),
            Key::ArrowUp => swallow(Mode::Normal, Some(Command::Focus(Toward::Up))),
            Key::ArrowDown => swallow(Mode::Normal, Some(Command::Focus(Toward::Down))),
            Key::B if modifiers.ctrl => swallow(Mode::Normal, Some(Command::SendPrefix)),
            // The character this key types arrives as its own event.
            _ if types_a_character(*key, *modifiers) => swallow(Mode::Action, None),
            _ => swallow(Mode::Normal, None),
        },

        (Mode::ConfirmClose, Event::Text(text)) => {
            swallow(Mode::Normal, (text == "y").then_some(Command::Close))
        }
        (
            Mode::ConfirmClose,
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            },
        ) => {
            if types_a_character(*key, *modifiers) {
                swallow(Mode::ConfirmClose, None)
            } else {
                swallow(Mode::Normal, None)
            }
        }

        _ => pass,
    }
}

/// Whether pressing `key` is followed by a text event carrying a character.
fn types_a_character(key: Key, modifiers: Modifiers) -> bool {
    if modifiers.ctrl || modifiers.command {
        return false;
    }
    !matches!(
        key,
        Key::Escape
            | Key::Enter
            | Key::Tab
            | Key::Backspace
            | Key::Delete
            | Key::Insert
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
            | Key::ArrowLeft
            | Key::ArrowRight
            | Key::ArrowUp
            | Key::ArrowDown
            | Key::F1
            | Key::F2
            | Key::F3
            | Key::F4
            | Key::F5
            | Key::F6
            | Key::F7
            | Key::F8
            | Key::F9
            | Key::F10
            | Key::F11
            | Key::F12
    )
}

struct Shown {
    /// The pane's terminal has keyboard focus.
    focused: bool,
    /// The user asked to run the program again.
    restart: bool,
    /// The header's pull request was clicked.
    opened_pull_request: Option<PullRequest>,
    /// One of the suggestions was clicked.
    used_suggestion: Option<usize>,
}

/// A fresh prompt or a line or two of output is not worth the model's time.
fn is_worth_reviewing(text: &str) -> bool {
    let lines = text.lines().filter(|line| !line.trim().is_empty()).count();
    let characters = text.chars().filter(|c| !c.is_whitespace()).count();
    lines >= 3 && characters >= 80
}

/// One pane: the strip that carries the Inkling review of the session, then
/// the terminal. `highlighted` marks the active pane among several;
/// `model_loading` says the model is still being read into memory.
fn show_pane(
    ui: &mut Ui,
    pane: &mut Pane,
    highlighted: bool,
    model_loading: bool,
    agent: bool,
) -> Shown {
    let palette = Palette::for_ui(ui);
    ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
    let session = &pane.session;
    let review = &pane.review;
    let mut restart = false;
    let mut opened_pull_request = None;
    let mut used_suggestion = None;

    let header = egui::Frame::new()
        .fill(palette.surface)
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // One row of fixed height, so the terminal below does not resize
            // when a mark appears or the description changes.
            ui.set_min_height(HEADER_ROW);
            ui.horizontal(|ui| {
                if review.finished {
                    finished_mark(ui, &palette);
                }
                if review.needs_input {
                    question_mark(ui, &palette);
                }
                if let Some(pull_request) = pane.pull_requests.last() {
                    let label =
                        RichText::new(format!("PR #{}", pull_request.number)).color(palette.accent);
                    let link = ui
                        .add(egui::Label::new(label).sense(Sense::click()))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(format!(
                            "Open in the GitHub menu\n{}",
                            pull_request.url()
                        ));
                    if link.clicked() {
                        opened_pull_request = Some(pull_request.clone());
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(exit) = session.exit() {
                        restart = ui.button("Restart").clicked();
                        let ended = match exit.code {
                            Some(code) => format!("ended (exit code {code})"),
                            None => "ended".to_owned(),
                        };
                        ui.label(RichText::new(ended).color(palette.text_secondary));
                    }
                    if review.pending.is_some() {
                        ui.add(egui::Spinner::new().size(12.0).color(palette.good));
                    }
                    // What the session is doing takes the rest of the row.
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        show_review(ui, &palette, review, model_loading);
                    });
                });
            });
            // A coding agent always has the row, so the terminal below keeps
            // its size as suggestions come and go.
            if agent {
                ui.add_space(5.0);
                used_suggestion = suggestion_row(ui, &palette, &pane.suggest);
            }
        })
        .response
        .rect;

    // A line under the strip, in its own row so it does not cover the terminal.
    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0, palette.baseline);
    if highlighted {
        let strip = Rect::from_min_max(header.min, pos2(header.right(), header.top() + 2.0));
        ui.painter().rect_filled(strip, 0, palette.accent);
    }

    let response = terminal::view::show(ui, &mut pane.session);
    Shown {
        focused: response.has_focus(),
        restart,
        opened_pull_request,
        used_suggestion,
    }
}

/// The keys that send each suggestion: Cmd+W, Cmd+E and Cmd+R. Cmd+Q stays
/// Quit.
pub const SUGGESTION_KEYS: [Key; suggest::MAX] = [Key::W, Key::E, Key::R];

/// The suggestions one per line, each with the key that sends it. As many
/// lines as the model gave suggestions; one line of status before any.
/// Returns the one clicked.
fn suggestion_row(ui: &mut Ui, palette: &Palette, suggestions: &suggest::Suggestions) -> Option<usize> {
    let mut used = None;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        if suggestions.list.is_empty() {
            let text = if suggestions.pending.is_some() {
                "Suggesting what to send next"
            } else {
                "Suggestions appear when the session settles"
            };
            ui.horizontal(|ui| {
                ui.set_height(SUGGESTION_ROW);
                ui.label(RichText::new(text).size(11.0).color(palette.text_secondary));
            });
            return;
        }
        let width = ui.available_width();
        for (index, text) in suggestions.list.iter().enumerate() {
            let shortcut = egui::KeyboardShortcut::new(Modifiers::COMMAND, SUGGESTION_KEYS[index]);
            let keys = ui.ctx().format_shortcut(&shortcut);
            let mut job = egui::text::LayoutJob::default();
            job.append(
                &format!("{keys}  "),
                0.0,
                egui::TextFormat {
                    font_id: egui::FontId::monospace(10.5),
                    color: palette.accent,
                    ..Default::default()
                },
            );
            job.append(
                text,
                0.0,
                egui::TextFormat {
                    font_id: egui::FontId::proportional(11.5),
                    color: palette.text,
                    ..Default::default()
                },
            );
            job.wrap.max_width = width - 16.0;
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('…');
            let (rect, response) =
                ui.allocate_exact_size(vec2(width, SUGGESTION_ROW), Sense::click());
            let response = response
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(format!("Send \"{text}\" ({keys})"));
            let visuals = ui.style().interact(&response);
            ui.painter().rect_filled(rect, 4, visuals.weak_bg_fill);
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
            let at = pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0);
            ui.painter().galley(at, galley, palette.text);
            if response.clicked() {
                used = Some(index);
            }
        }
    });
    used
}

/// A blinking orange dot: a task ended here and has not been looked at.
fn finished_mark(ui: &mut Ui, palette: &Palette) {
    let (rect, response) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    // Half a second lit, half a second dim.
    let phase = ui.input(|input| input.time).fract();
    let orange = palette.series[1];
    let color = if phase < 0.5 {
        orange
    } else {
        orange.gamma_multiply(0.25)
    };
    ui.painter().circle_filled(rect.center(), 5.0, color);
    let until_change = 0.5 - phase % 0.5;
    ui.ctx()
        .request_repaint_after(Duration::from_secs_f64(until_change + 0.01));
    response.on_hover_text("Finished since you last looked");
}

/// A yellow question mark: the program is asking the user something.
fn question_mark(ui: &mut Ui, palette: &Palette) {
    let (rect, response) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), 7.0, palette.warning);
    // Dark on yellow reads in every theme; yellow alone is faint on white.
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "?",
        egui::FontId::proportional(11.0),
        egui::Color32::from_rgb(0x0b, 0x0b, 0x0b),
    );
    response.on_hover_text("Waiting for your input");
}

/// The summary, or what is happening instead of one. One line, cut short if
/// it does not fit; the full text is in the tooltip.
fn show_review(ui: &mut Ui, palette: &Palette, review: &Review, model_loading: bool) {
    let (text, color) = match (&review.summary, &review.error, &review.pending) {
        (_, Some(error), None) => (error.as_str(), palette.critical),
        (Some(summary), _, _) => (summary.as_str(), palette.text),
        (None, _, Some(_)) if model_loading => ("Loading the model", palette.text_secondary),
        (None, _, Some(_)) => ("Summarizing", palette.text_secondary),
        (None, None, None) => ("No review yet", palette.text_secondary),
    };
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        egui::FontId::proportional(11.5),
        color,
        ui.available_width(),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = false;
    ui.add(Label::new(job).selectable(false))
        .on_hover_text(text);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// Feeds events through `step`, returning the final mode, the commands,
    /// and how many events were passed on.
    fn run(events: &[Event]) -> (Mode, Vec<Command>, usize) {
        let mut mode = Mode::Normal;
        let mut commands = Vec::new();
        let mut passed = 0;
        for event in events {
            let step = step(mode, event);
            mode = step.mode;
            commands.extend(step.command);
            passed += usize::from(step.pass_on);
        }
        (mode, commands, passed)
    }

    fn prefix() -> Event {
        key(Key::B, Modifiers::CTRL)
    }

    #[test]
    fn ordinary_typing_is_passed_on() {
        let events = [key(Key::A, Modifiers::NONE), Event::Text("a".to_owned())];
        assert_eq!(run(&events), (Mode::Normal, vec![], 2));
    }

    #[test]
    fn prefix_then_percent_splits_right() {
        let events = [
            prefix(),
            key(Key::Num5, Modifiers::SHIFT),
            Event::Text("%".to_owned()),
        ];
        assert_eq!(
            run(&events),
            (Mode::Normal, vec![Command::Split(Direction::Right)], 0)
        );
    }

    #[test]
    fn prefix_then_quote_splits_down() {
        let events = [
            prefix(),
            key(Key::Quote, Modifiers::SHIFT),
            Event::Text("\"".to_owned()),
        ];
        assert_eq!(
            run(&events),
            (Mode::Normal, vec![Command::Split(Direction::Down)], 0)
        );
    }

    #[test]
    fn prefix_then_space_rotates() {
        let events = [
            prefix(),
            key(Key::Space, Modifiers::NONE),
            Event::Text(" ".to_owned()),
        ];
        assert_eq!(run(&events), (Mode::Normal, vec![Command::Rotate], 0));
    }

    #[test]
    fn prefix_then_arrow_moves_focus() {
        let events = [prefix(), key(Key::ArrowLeft, Modifiers::NONE)];
        assert_eq!(
            run(&events),
            (Mode::Normal, vec![Command::Focus(Toward::Left)], 0)
        );
    }

    #[test]
    fn prefix_twice_sends_it_to_the_program() {
        let events = [prefix(), prefix()];
        assert_eq!(run(&events), (Mode::Normal, vec![Command::SendPrefix], 0));
    }

    #[test]
    fn closing_needs_confirmation() {
        let ask = [
            prefix(),
            key(Key::X, Modifiers::NONE),
            Event::Text("x".to_owned()),
        ];
        assert_eq!(run(&ask), (Mode::ConfirmClose, vec![], 0));

        let mut yes = ask.to_vec();
        yes.extend([key(Key::Y, Modifiers::NONE), Event::Text("y".to_owned())]);
        assert_eq!(run(&yes), (Mode::Normal, vec![Command::Close], 0));

        let mut no = ask.to_vec();
        no.extend([key(Key::N, Modifiers::NONE), Event::Text("n".to_owned())]);
        assert_eq!(run(&no), (Mode::Normal, vec![], 0));
    }

    #[test]
    fn escape_and_unknown_keys_leave_action_mode() {
        assert_eq!(
            run(&[prefix(), key(Key::Escape, Modifiers::NONE)]),
            (Mode::Normal, vec![], 0)
        );
        let unknown = [
            prefix(),
            key(Key::Q, Modifiers::NONE),
            Event::Text("q".to_owned()),
        ];
        assert_eq!(run(&unknown), (Mode::Normal, vec![], 0));
        // The key after that is typed normally again.
        let mut then_typing = unknown.to_vec();
        then_typing.push(Event::Text("a".to_owned()));
        assert_eq!(run(&then_typing).2, 1);
    }
}
