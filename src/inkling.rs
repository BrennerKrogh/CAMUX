//! The local model behind Inkling. Loads a model server on demand for terminal
//! reviews and Code Map file summaries.
//!
//! Which model is loaded depends on how much memory is free at the time; see
//! [`MODELS`]. All model work happens on one background thread, one request
//! at a time, most urgent first: see [`Priority`].

use std::fs::File;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const HOST: &str = "http://127.0.0.1:8001";

/// A model that can write the reviews.
struct Model {
    /// Shown in the diagnostics menu.
    name: &'static str,
    /// Weights file, relative to the home directory.
    file: &'static str,
    /// Server options particular to the model: the sampling its authors
    /// recommend, and as little deliberation as it allows, since thinking is
    /// slow and a summary needs little.
    options: &'static [&'static str],
}

/// The models camux knows, most capable first. The first one that fits in
/// free memory is loaded.
const MODELS: [Model; 2] = [
    Model {
        name: "Inkling-2-Mini",
        file: ".camux/models/Inkling-2-Mini-GGUF/Mainline_Support/Inkling-2-Mini-UD-Q3_K_XL.gguf",
        options: &[
            "--temp",
            "1.0",
            "--top-p",
            "1.0",
            "--top-k",
            "0",
            "--min-p",
            "0.0",
            "--reasoning-effort",
            "minimal",
        ],
    },
    Model {
        name: "Qwen3.5-4B",
        file: ".camux/models/Qwen3.5-4B-GGUF/Qwen3.5-4B-Q4_K_M.gguf",
        options: &[
            "--temp",
            "0.7",
            "--top-p",
            "0.8",
            "--top-k",
            "20",
            "--min-p",
            "0.0",
            "--presence-penalty",
            "1.5",
            "--reasoning",
            "off",
        ],
    },
];
/// Memory a loaded model needs beyond the size of its file, for its working
/// context, and what should stay free for everything else.
const MEMORY_OVERHEAD: f64 = 1.1;
const MEMORY_RESERVE: u64 = 2 * 1024 * 1024 * 1024;
/// A server camux started is stopped after this long without a request, so
/// the memory is given back and the next load can choose afresh.
const UNLOAD_AFTER: Duration = Duration::from_secs(10 * 60);
/// Where the server binary may be. An app started from the Finder does not
/// have Homebrew on its PATH.
const SERVER_PATHS: [&str; 3] = [
    "/opt/homebrew/bin/llama-server",
    "/usr/local/bin/llama-server",
    "llama-server",
];
/// Loading 13.6 GB of weights takes about half a minute; allow far more.
const LOAD_TIMEOUT: Duration = Duration::from_secs(240);
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(300);
/// How often the server is checked while nothing is being asked of it.
const IDLE_CHECK: Duration = Duration::from_secs(5);

/// What the model reports about a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// What the session is about, as a short title.
    pub topic: String,
    /// The program has stopped to ask the user something.
    pub needs_input: bool,
}

/// Where a new activity belongs among the tasks so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    /// Position in the list of tasks offered, counted from one; 0 for a new
    /// task.
    pub task: usize,
    /// A name for the new task, when `task` is 0.
    pub new_name: String,
}

/// What one part of a codebase uses another for, and how much that matters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionUse {
    pub text: String,
    /// 1 (incidental) to 4 (critical).
    pub importance: u8,
}

/// How soon a request is served. The model handles one request at a time,
/// so anything a person is waiting on goes ahead of background work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// The user has just selected the thing this describes.
    Selected,
    /// One batch of visible cards in a user-initiated Code Map search.
    Search,
    /// One step of a summary of a day's work the user asked for.
    Report,
    /// A terminal's summary, shown above the terminal.
    Summary,
    /// Sorting a session's activity into a task for the tracker.
    Tracking,
    /// A file description for the code map.
    File,
    /// A connection between two folders, described ahead of being selected.
    GroupConnection,
    /// A connection between two files, described ahead of being selected.
    /// There are many of these, so they go last.
    FileConnection,
    /// A summary of a past day nobody has summarized yet.
    Backfill,
}

impl Priority {
    /// Work nobody is waiting on. It is held back only while the user has
    /// paused it.
    fn is_background(self) -> bool {
        self >= Self::File
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Selected => "Selected",
            Self::Search => "Code Map search",
            Self::Report => "Day summary",
            Self::Summary => "Summary",
            Self::Tracking => "Tracking",
            Self::File => "File",
            Self::GroupConnection => "Folder connection",
            Self::FileConnection => "File connection",
            Self::Backfill => "Past day summary",
        }
    }
}

/// What the model is doing and what is lined up behind it, most urgent
/// first.
#[derive(Clone, Debug, Default)]
pub struct QueueView {
    pub running: Option<String>,
    pub waiting: Vec<(Priority, String)>,
    /// Requests waiting beyond the ones listed.
    pub more: usize,
    /// The user's switch for holding back background work. Shared with the
    /// model, so setting it here takes effect.
    pub paused: Arc<AtomicBool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FileSummary {
    pub brief: String,
    pub detail: String,
    /// A missing field identifies summaries written before service detection.
    #[serde(default)]
    pub services: Option<Vec<ServiceUse>>,
    /// Missing when the cached file has yet to be scanned for data it owns.
    #[serde(default)]
    pub data_objects: Option<Vec<DataObject>>,
}

#[derive(Deserialize)]
pub struct MapSearch {
    pub matches: Vec<MapMatch>,
}

#[derive(Deserialize)]
pub struct MapMatch {
    pub card: usize,
    pub reason: String,
    pub line: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServiceUse {
    pub name: String,
    pub kind: ServiceKind,
    #[serde(default)]
    pub line: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub evidence: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DataObject {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub line: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub evidence: String,
}

pub const MAX_DATA_OBJECTS: usize = 10;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ServiceKind {
    Other,
    Api,
    Messaging,
    Storage,
    SourceControl,
    Database,
    Security,
}

/// Runs the server and stops it again if camux goes away, however camux
/// ends: `$PPID` is camux, and the loop notices when it is gone.
const WATCHDOG: &str = r#"
"$@" &
child=$!
trap 'kill $child 2>/dev/null; exit 0' TERM INT HUP
while kill -0 "$PPID" 2>/dev/null && kill -0 $child 2>/dev/null; do sleep 2; done
kill $child 2>/dev/null
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// No server is running; the model is not in memory.
    NotLoaded,
    /// The server is starting and reading the weights.
    Loading,
    /// The model is in memory and waiting.
    Idle,
    /// The model is writing a summary.
    Working,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Status {
    pub state: State,
    /// Summaries waiting their turn, not counting the one in progress.
    pub queued: usize,
    pub completed: u32,
    /// How long the most recent summary took.
    pub last_duration: Option<Duration>,
    /// The model the server is running, once known.
    pub model: Option<String>,
}

mod prompts;
pub use prompts::{Prompt, PromptSettings};

enum Job {
    Summarize {
        text: String,
        reply: Sender<Result<Summary, String>>,
    },
    DescribeFile {
        text: String,
        reply: Sender<Result<FileSummary, String>>,
    },
    Assign {
        text: String,
        reply: Sender<Result<Assignment, String>>,
    },
    DescribeConnection {
        text: String,
        reply: Sender<Result<ConnectionUse, String>>,
    },
    SearchMap {
        text: String,
        reply: Sender<Result<MapSearch, String>>,
    },
    /// Any request answered as JSON with the given properties.
    Json {
        prompt: Prompt,
        text: String,
        properties: Value,
        max_tokens: u32,
        reply: Sender<Result<String, String>>,
    },
}

impl Job {
    fn prompt(&self) -> Prompt {
        match self {
            Self::Summarize { .. } => Prompt::TerminalRecap,
            Self::DescribeFile { .. } => Prompt::MapFile,
            Self::Assign { .. } => Prompt::TrackerTask,
            Self::DescribeConnection { .. } => Prompt::MapConnection,
            Self::SearchMap { .. } => Prompt::MapSearch,
            Self::Json { prompt, .. } => *prompt,
        }
    }
}

/// A request waiting for the model.
struct Queued {
    priority: Priority,
    /// Order of arrival, to keep equal priorities first come, first served.
    sequence: u64,
    /// Shown in the diagnostics menu.
    label: String,
    /// Set by the requester when the answer is no longer wanted.
    cancelled: Option<Arc<AtomicBool>>,
    job: Job,
}

impl Queued {
    /// Sorts the queue: most urgent first, and within a level the oldest
    /// first. The exception is what the user selects: the newest selection
    /// is the one they are looking at, so it goes ahead of earlier ones.
    fn order(&self) -> (Priority, u64) {
        match self.priority {
            Priority::Selected => (self.priority, u64::MAX - self.sequence),
            _ => (self.priority, self.sequence),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
            .as_ref()
            .is_some_and(|cancelled| cancelled.load(Ordering::Relaxed))
    }
}

/// How many waiting requests the diagnostics menu lists.
const QUEUE_LISTED: usize = 40;

struct Shared {
    prompts: Mutex<PromptSettings>,
    /// Requests waiting for the model, in no particular order.
    queue: Mutex<Vec<Queued>>,
    /// Signalled when a request is added.
    arrived: Condvar,
    sequence: AtomicU64,
    /// The request the model is working on.
    running: Mutex<Option<String>>,
    /// The user has paused background work.
    paused: Arc<AtomicBool>,
    status: Mutex<Status>,
    /// Process id of the server's watchdog, or 0 if camux did not start one.
    server_pid: AtomicU32,
}

/// Handle to the model. Cheap to clone.
#[derive(Clone)]
pub struct Inkling {
    shared: Arc<Shared>,
}

impl Inkling {
    /// Starts the background thread. `ctx` is repainted whenever the status
    /// changes or a summary is ready.
    pub fn start(ctx: &egui::Context, prompts: PromptSettings) -> Self {
        let shared = Arc::new(Shared {
            prompts: Mutex::new(prompts),
            queue: Mutex::new(Vec::new()),
            arrived: Condvar::new(),
            sequence: AtomicU64::new(0),
            running: Mutex::new(None),
            paused: Arc::new(AtomicBool::new(false)),
            status: Mutex::new(Status {
                state: State::NotLoaded,
                queued: 0,
                completed: 0,
                last_duration: None,
                model: None,
            }),
            server_pid: AtomicU32::new(0),
        });
        let worker = Worker {
            shared: Arc::clone(&shared),
            ctx: ctx.clone(),
            server: None,
            last_used: Instant::now(),
        };
        std::thread::spawn(move || worker.run());
        Self { shared }
    }

    pub fn status(&self) -> Status {
        self.shared.status.lock().unwrap().clone()
    }

    /// What is running and what is waiting, for the diagnostics menu.
    pub fn queue(&self) -> QueueView {
        let running = self.shared.running.lock().unwrap().clone();
        let queue = self.shared.queue.lock().unwrap();
        let mut waiting: Vec<((Priority, u64), &str)> = queue
            .iter()
            .filter(|queued| !queued.is_cancelled())
            .map(|queued| (queued.order(), queued.label.as_str()))
            .collect();
        waiting.sort_unstable_by_key(|(order, _)| *order);
        QueueView {
            running,
            paused: Arc::clone(&self.shared.paused),
            more: waiting.len().saturating_sub(QUEUE_LISTED),
            waiting: waiting
                .into_iter()
                .take(QUEUE_LISTED)
                .map(|((priority, _), label)| (priority, label.to_owned()))
                .collect(),
        }
    }

    fn enqueue(
        &self,
        priority: Priority,
        label: String,
        cancelled: Option<Arc<AtomicBool>>,
        job: Job,
    ) {
        self.shared.status.lock().unwrap().queued += 1;
        self.shared.queue.lock().unwrap().push(Queued {
            priority,
            sequence: self.shared.sequence.fetch_add(1, Ordering::Relaxed),
            label,
            cancelled,
            job,
        });
        self.shared.arrived.notify_one();
    }

    /// Asks what one part of a codebase uses another for. `text` holds the
    /// import and usage lines; `label` names the connection in the queue.
    /// `priority` is [`Priority::Selected`] for a connection the user has
    /// just picked, otherwise one of the connection levels.
    pub fn describe_connection(
        &self,
        text: String,
        label: String,
        priority: Priority,
        cancelled: Arc<AtomicBool>,
    ) -> Receiver<Result<ConnectionUse, String>> {
        let (reply, answer) = mpsc::channel();
        self.enqueue(
            priority,
            label,
            Some(cancelled),
            Job::DescribeConnection { text, reply },
        );
        answer
    }

    pub fn search_map(
        &self,
        text: String,
        batch: usize,
        total: usize,
        cancelled: Arc<AtomicBool>,
    ) -> Receiver<Result<MapSearch, String>> {
        let (reply, answer) = mpsc::channel();
        self.enqueue(
            Priority::Search,
            format!("Search Code Map ({batch}/{total})"),
            Some(cancelled),
            Job::SearchMap { text, reply },
        );
        answer
    }

    /// Puts `text` to the model with the selected `prompt`, asking for a JSON object
    /// with `properties` (a JSON schema `properties` map; every property is
    /// required). The answer is the JSON text.
    pub fn complete_json(
        &self,
        priority: Priority,
        label: String,
        prompt: Prompt,
        text: String,
        properties: Value,
        max_tokens: u32,
    ) -> Receiver<Result<String, String>> {
        let (reply, answer) = mpsc::channel();
        self.enqueue(
            priority,
            label,
            None,
            Job::Json {
                prompt,
                text,
                properties,
                max_tokens,
                reply,
            },
        );
        answer
    }

    pub fn update_prompts(&self, prompts: PromptSettings) {
        *self.shared.prompts.lock().unwrap() = prompts;
    }

    /// Asks what the terminal showing `text` is about. The answer arrives on
    /// the returned channel; the model is loaded first if it is not already.
    pub fn summarize(&self, text: String) -> Receiver<Result<Summary, String>> {
        let (reply, answer) = mpsc::channel();
        self.enqueue(
            Priority::Summary,
            "Terminal summary".to_owned(),
            None,
            Job::Summarize { text, reply },
        );
        answer
    }

    /// Asks which of `tasks` the `activity` belongs to, or whether it is a
    /// new one. `previous` is the position in `tasks`, from zero, of the task
    /// the same session was last on.
    pub fn assign_task(
        &self,
        tasks: &[String],
        previous: Option<usize>,
        activity: &str,
    ) -> Receiver<Result<Assignment, String>> {
        let mut text = String::from("Tasks so far:\n");
        if tasks.is_empty() {
            text.push_str("(none yet)\n");
        }
        for (index, task) in tasks.iter().enumerate() {
            text.push_str(&format!("{}. {task}\n", index + 1));
        }
        if let Some(previous) = previous {
            text.push_str(&format!(
                "\nThis session's previous task: {}\n",
                previous + 1
            ));
        }
        text.push_str(&format!("\nNew activity: {activity}"));

        let (reply, answer) = mpsc::channel();
        self.enqueue(
            Priority::Tracking,
            format!("Sort into a task: {activity}"),
            None,
            Job::Assign { text, reply },
        );
        answer
    }

    pub fn describe_file(
        &self,
        text: String,
        cancelled: Arc<AtomicBool>,
    ) -> Receiver<Result<FileSummary, String>> {
        let (reply, answer) = mpsc::channel();
        // The request begins with the file's path.
        let path = text
            .lines()
            .next()
            .and_then(|line| line.split_once(": "))
            .map_or("a file", |(_, path)| path);
        self.enqueue(
            Priority::File,
            format!("Describe {path}"),
            Some(cancelled),
            Job::DescribeFile { text, reply },
        );
        answer
    }

    /// Stops the server if camux started it. Call when the app quits.
    pub fn shutdown(&self) {
        let pid = self.shared.server_pid.swap(0, Ordering::AcqRel);
        if pid != 0 {
            // SAFETY: signalling a process id has no memory-safety conditions.
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
    }
}

struct Worker {
    shared: Arc<Shared>,
    ctx: egui::Context,
    /// The watchdog process, if camux started the server.
    server: Option<Child>,
    /// When a summary was last asked for.
    last_used: Instant,
}

impl Worker {
    fn run(mut self) {
        self.refresh();
        loop {
            let Some(next) = self.next() else {
                // Nothing came in for a while.
                if self.server.is_some() && self.last_used.elapsed() > UNLOAD_AFTER {
                    self.stop_server();
                }
                self.refresh();
                continue;
            };
            self.update(|status| status.queued = status.queued.saturating_sub(1));
            if next.is_cancelled() {
                continue;
            }
            *self.shared.running.lock().unwrap() = Some(next.label);
            let instructions = self
                .shared
                .prompts
                .lock()
                .unwrap()
                .text(next.job.prompt())
                .to_owned();
            match next.job {
                Job::Summarize { text, reply } => {
                    let _ = reply.send(self.run_summary(|| complete(&instructions, &text)));
                }
                Job::DescribeFile { text, reply } => {
                    let _ = reply.send(self.run_summary(|| complete_file(&instructions, &text)));
                }
                Job::Assign { text, reply } => {
                    let _ =
                        reply.send(self.run_summary(|| complete_assignment(&instructions, &text)));
                }
                Job::DescribeConnection { text, reply } => {
                    let _ =
                        reply.send(self.run_summary(|| complete_connection(&instructions, &text)));
                }
                Job::SearchMap { text, reply } => {
                    let _ =
                        reply.send(self.run_summary(|| complete_map_search(&instructions, &text)));
                }
                Job::Json {
                    text,
                    properties,
                    max_tokens,
                    reply,
                    ..
                } => {
                    let _ = reply.send(self.run_summary(|| {
                        completion_with(&instructions, &text, properties, max_tokens)
                    }));
                }
            }
            *self.shared.running.lock().unwrap() = None;
            self.last_used = Instant::now();
            self.ctx.request_repaint();
        }
    }

    /// Takes the most urgent waiting request, the oldest among equals.
    /// Waits up to [`IDLE_CHECK`] for one to arrive.
    fn next(&mut self) -> Option<Queued> {
        // Background work stops only when the user pauses it.
        let held = self.shared.paused.load(Ordering::Relaxed);
        let ready = |queued: &Queued| !(held && queued.priority.is_background());

        let mut queue = self.shared.queue.lock().unwrap();
        // Requests whose answer is no longer wanted are dropped here, so they
        // neither take a turn nor show in the queue.
        let before = queue.len();
        queue.retain(|queued| !queued.is_cancelled());
        let dropped = before - queue.len();
        if dropped > 0 {
            let mut status = self.shared.status.lock().unwrap();
            status.queued = status.queued.saturating_sub(dropped);
        }
        if !queue.iter().any(ready) {
            queue = self
                .shared
                .arrived
                .wait_timeout(queue, IDLE_CHECK)
                .unwrap()
                .0;
        }
        let index = queue
            .iter()
            .enumerate()
            .filter(|(_, queued)| ready(queued) && !queued.is_cancelled())
            .min_by_key(|(_, queued)| queued.order())
            .map(|(index, _)| index)?;
        Some(queue.swap_remove(index))
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        let mut status = self.shared.status.lock().unwrap();
        let before = status.state.clone();
        change(&mut status);
        if status.state != before {
            self.ctx.request_repaint();
        }
    }

    fn set(&self, state: State) {
        self.update(|status| status.state = state);
    }

    /// Brings the status in line with whether a server is answering, without
    /// starting one.
    fn refresh(&mut self) {
        let healthy = health() == Health::Ready;
        let model = healthy.then(served_model).flatten();
        self.update(|status| {
            match (&status.state, healthy) {
                (State::Failed(_), false) => {}
                (_, true) => status.state = State::Idle,
                (_, false) => status.state = State::NotLoaded,
            }
            status.model = model;
        });
    }

    /// Stops the server camux started, freeing the model's memory.
    fn stop_server(&mut self) {
        if let Some(mut server) = self.server.take() {
            self.shared.server_pid.store(0, Ordering::Release);
            // SAFETY: signalling a process id has no memory-safety conditions.
            unsafe { libc::kill(server.id() as i32, libc::SIGTERM) };
            let _ = server.wait();
        }
    }

    fn run_summary<T>(
        &mut self,
        complete: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        if let Err(error) = self.ensure_loaded() {
            self.set(State::Failed(error.clone()));
            return Err(error);
        }
        self.set(State::Working);
        let started = Instant::now();
        let result = complete();
        match &result {
            Ok(_) => {
                let model = served_model();
                self.update(|status| {
                    status.state = State::Idle;
                    status.completed += 1;
                    status.last_duration = Some(started.elapsed());
                    status.model = model;
                });
            }
            Err(error) => self.set(State::Failed(error.clone())),
        }
        result
    }

    /// Makes sure a server is answering, starting one and waiting for the
    /// model to load if necessary.
    fn ensure_loaded(&mut self) -> Result<(), String> {
        if health() == Health::Ready {
            return Ok(());
        }
        self.set(State::Loading);
        if health() == Health::Down {
            self.start_server()?;
        }
        let deadline = Instant::now() + LOAD_TIMEOUT;
        loop {
            if health() == Health::Ready {
                return Ok(());
            }
            if let Some(server) = &mut self.server
                && let Ok(Some(_)) = server.try_wait()
            {
                self.server = None;
                self.shared.server_pid.store(0, Ordering::Release);
                return Err(format!(
                    "The model server stopped while loading. See {}",
                    log_path().display()
                ));
            }
            if Instant::now() > deadline {
                return Err("The model did not finish loading in time".to_owned());
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    fn start_server(&mut self) -> Result<(), String> {
        let (model, weights) = choose_model(available_memory())?;
        self.update(|status| status.model = Some(model.name.to_owned()));
        let server = SERVER_PATHS
            .iter()
            .find(|path| !path.contains('/') || std::path::Path::new(path).is_file())
            .ok_or("llama-server is not installed")?;

        let log = log_path();
        if let Some(directory) = log.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        let output = File::create(&log).map_err(|error| error.to_string())?;
        let errors = output.try_clone().map_err(|error| error.to_string())?;

        let child = Command::new("/bin/sh")
            .args(["-c", WATCHDOG, "camux-inkling", server, "-m"])
            .arg(&weights)
            .args(model.options)
            .args([
                "--alias",
                model.name,
                "--host",
                "127.0.0.1",
                "--port",
                "8001",
                "-ngl",
                "99",
                "-c",
                "16384",
                "-np",
                "1",
            ])
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(errors)
            .spawn()
            .map_err(|error| format!("Could not start the model server: {error}"))?;
        self.shared.server_pid.store(child.id(), Ordering::Release);
        self.server = Some(child);
        Ok(())
    }
}

/// Memory that could be given to a model without pushing the system into
/// swap: everything not held by apps, the kernel, or the compressor.
fn available_memory() -> u64 {
    let Ok(mut system) = sysinfo::System::new() else {
        return 0;
    };
    system.refresh_memory();
    system.total_memory().saturating_sub(system.used_memory())
}

/// The most capable installed model that fits in `available` bytes, or the
/// smallest installed one if none fits.
fn choose_model(available: u64) -> Result<(&'static Model, PathBuf), String> {
    let home = std::env::home_dir().ok_or("No home directory")?;
    let installed: Vec<(&Model, PathBuf, u64)> = MODELS
        .iter()
        .filter_map(|model| {
            let path = home.join(model.file);
            let size = std::fs::metadata(&path).ok()?.len();
            Some((model, path, size))
        })
        .collect();
    let needs = |size: u64| (size as f64 * MEMORY_OVERHEAD) as u64 + MEMORY_RESERVE;
    installed
        .iter()
        .find(|(_, _, size)| needs(*size) <= available)
        .or_else(|| installed.iter().min_by_key(|(_, _, size)| *size))
        .map(|(model, path, _)| (*model, path.clone()))
        .ok_or_else(|| "No model is installed under ~/.camux/models".to_owned())
}

/// The name of the model the running server reports.
fn served_model() -> Option<String> {
    let mut response = agent(Duration::from_secs(2))
        .get(&format!("{HOST}/v1/models"))
        .call()
        .ok()?;
    let body: Value = response.body_mut().read_json().ok()?;
    body["data"][0]["id"].as_str().map(str::to_owned)
}

fn log_path() -> PathBuf {
    std::env::home_dir()
        .unwrap_or_default()
        .join(".camux/inkling.log")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Health {
    /// Nothing is listening.
    Down,
    /// The server is up but still loading the model.
    Loading,
    Ready,
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

fn health() -> Health {
    match agent(Duration::from_secs(2))
        .get(&format!("{HOST}/health"))
        .call()
    {
        Ok(response) if response.status().is_success() => Health::Ready,
        Ok(_) => Health::Loading,
        Err(_) => Health::Down,
    }
}

fn complete(instructions: &str, text: &str) -> Result<Summary, String> {
    let content = completion(
        instructions,
        text,
        json!({ "topic": {"type":"string"}, "needs_input": {"type":"boolean"} }),
    )?;
    // A server that ignored the format still gives a usable topic.
    let (topic, needs_input) = match serde_json::from_str::<Value>(&content) {
        Ok(answer) => (
            tidy(answer["topic"].as_str().unwrap_or_default()),
            answer["needs_input"].as_bool().unwrap_or(false),
        ),
        Err(_) => (tidy(&content), false),
    };
    if topic.is_empty() {
        return Err("The model returned no summary".to_owned());
    }
    Ok(Summary { topic, needs_input })
}

fn complete_assignment(instructions: &str, text: &str) -> Result<Assignment, String> {
    let content = completion(
        instructions,
        text,
        json!({ "task": {"type":"integer"}, "new_name": {"type":"string"} }),
    )?;
    let answer: Value = serde_json::from_str(&content)
        .map_err(|error| format!("Unreadable task assignment: {error}"))?;
    Ok(Assignment {
        task: answer["task"].as_u64().unwrap_or(0) as usize,
        new_name: tidy(answer["new_name"].as_str().unwrap_or_default()),
    })
}

fn complete_connection(instructions: &str, text: &str) -> Result<ConnectionUse, String> {
    let content = completion(
        instructions,
        text,
        json!({
            "use": {"type":"string"},
            "importance": {"type":"integer", "enum":[1, 2, 3, 4]},
        }),
    )?;
    let answer: Value = serde_json::from_str(&content)
        .map_err(|error| format!("Unreadable connection description: {error}"))?;
    let description = tidy(answer["use"].as_str().unwrap_or_default());
    if description.is_empty() {
        return Err("The model returned no description".to_owned());
    }
    Ok(ConnectionUse {
        text: description,
        importance: answer["importance"].as_u64().unwrap_or(2).clamp(1, 4) as u8,
    })
}

fn complete_file(instructions: &str, text: &str) -> Result<FileSummary, String> {
    let answer = completion(
        instructions,
        text,
        json!({
            "brief": {"type":"string"}, "detail": {"type":"string"},
            "services": {"type":"array", "maxItems":6, "items": {
                "type":"object", "properties": {
                    "name":{"type":"string"}, "kind":{"type":"string", "enum":[
                        "other", "api", "messaging", "storage", "source_control", "database", "security"
                    ]}, "evidence":{"type":"string"}
                }, "required":["name", "kind", "evidence"], "additionalProperties":false
            }},
            "data_objects": {"type":"array", "maxItems":MAX_DATA_OBJECTS, "items": {
                "type":"object", "properties": {
                    "name":{"type":"string"}, "description":{"type":"string"}, "evidence":{"type":"string"}
                }, "required":["name", "description", "evidence"], "additionalProperties":false
            }}
        }),
    )?;
    let parsed: FileSummary =
        serde_json::from_str(&answer).map_err(|error| format!("Invalid file summary: {error}"))?;
    let detail = tidy(&parsed.detail);
    let brief = tidy(&parsed.brief);
    let mut short = String::new();
    for word in brief.split_whitespace().take(10) {
        if short.chars().count() + word.chars().count() + 1 > 72 {
            break;
        }
        if !short.is_empty() {
            short.push(' ');
        }
        short.push_str(word);
    }
    if short.is_empty() || detail.is_empty() {
        return Err("The model returned an incomplete file summary".into());
    }
    Ok(FileSummary {
        brief: short,
        detail,
        services: Some(parsed.services.unwrap_or_default()),
        data_objects: Some(parsed.data_objects.unwrap_or_default()),
    })
}

fn complete_map_search(instructions: &str, text: &str) -> Result<MapSearch, String> {
    let output = completion(
        instructions,
        text,
        json!({"matches": {"type": "array", "maxItems": 6, "items": {
            "type": "object", "properties": {"card":{"type":"integer"}, "reason":{"type":"string"}, "line":{"type":"integer"}},
            "required":["card", "reason", "line"], "additionalProperties":false
        }}}),
    )?;
    serde_json::from_str(&output).map_err(|error| format!("Unreadable Code Map results: {error}"))
}

fn completion(instructions: &str, text: &str, properties: Value) -> Result<String, String> {
    let max_tokens = if properties.get("data_objects").is_some() {
        1280
    } else if properties.get("matches").is_some() {
        480
    } else {
        300
    };
    completion_with(instructions, text, properties, max_tokens)
}

fn completion_with(
    instructions: &str,
    text: &str,
    properties: Value,
    max_tokens: u32,
) -> Result<String, String> {
    let required: Vec<_> = properties.as_object().unwrap().keys().collect();
    let request = json!({
        "max_tokens": max_tokens,
        "messages": [
            {"role": "system", "content": instructions},
            {"role": "user", "content": text},
        ],
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "summary",
                "strict": true,
                "schema": {
                    "type": "object",
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false,
                },
            },
        },
    });
    let mut response = agent(SUMMARY_TIMEOUT)
        .post(&format!("{HOST}/v1/chat/completions"))
        .send_json(&request)
        .map_err(|error| format!("The model server did not answer: {error}"))?;
    let status = response.status();
    let body: Value = response
        .body_mut()
        .read_json()
        .map_err(|error| format!("Unreadable answer from the model server: {error}"))?;
    if !status.is_success() {
        let message = body["error"]["message"].as_str().unwrap_or("unknown error");
        return Err(format!("The model server refused the request: {message}"));
    }
    body["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "The model returned no summary".to_owned())
}

/// One line of plain text, whatever the model wrapped it in.
fn tidy(answer: &str) -> String {
    answer
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c| c == '"' || c == '\'' || c == '*' || c == '`')
        .to_owned()
}
