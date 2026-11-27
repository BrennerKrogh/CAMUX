//! The local model behind the Inkling reviews: loads a model server when
//! first needed and turns terminal text into short summaries.
//!
//! Which model is loaded depends on how much memory is free at the time; see
//! [`MODELS`]. All model work happens on one background thread, one request
//! at a time.

use std::fs::File;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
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
            "--temp", "1.0", "--top-p", "1.0", "--top-k", "0", "--min-p", "0.0",
            "--reasoning-effort", "minimal",
        ],
    },
    Model {
        name: "Qwen3.5-4B",
        file: ".camux/models/Qwen3.5-4B-GGUF/Qwen3.5-4B-Q4_K_M.gguf",
        options: &[
            "--temp", "0.7", "--top-p", "0.8", "--top-k", "20", "--min-p", "0.0",
            "--presence-penalty", "1.5", "--reasoning", "off",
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

const INSTRUCTIONS: &str = "You are shown the recent contents of a terminal \
running a coding agent or a shell. Answer in JSON with two fields.\n\
topic: what this session is working on now, as a short title of at most 8 \
words, like a ticket title (for example: Codebase 3D visualization research). \
If the work changed direction, title the most recent direction, not the \
first request. Describe the subject of the work, never who is waiting for \
whom, and never mention the user, the prompt, or the tool by name.\n\
needs_input: true only if the program has stopped to ask the user something \
specific: a question, a choice between options, or approval to run a \
command. An empty prompt that is simply ready for the next request is false. \
Work still running is false.";

/// What the model reports about a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// What the session is about, as a short title.
    pub topic: String,
    /// The program has stopped to ask the user something.
    pub needs_input: bool,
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

enum Job {
    Summarize {
        text: String,
        reply: Sender<Result<Summary, String>>,
    },
}

struct Shared {
    status: Mutex<Status>,
    /// Process id of the server's watchdog, or 0 if camux did not start one.
    server_pid: AtomicU32,
}

/// Handle to the model. Cheap to clone.
#[derive(Clone)]
pub struct Inkling {
    jobs: Sender<Job>,
    shared: Arc<Shared>,
}

impl Inkling {
    /// Starts the background thread. `ctx` is repainted whenever the status
    /// changes or a summary is ready.
    pub fn start(ctx: &egui::Context) -> Self {
        let (jobs, queue) = mpsc::channel();
        let shared = Arc::new(Shared {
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
        std::thread::spawn(move || worker.run(queue));
        Self { jobs, shared }
    }

    pub fn status(&self) -> Status {
        self.shared.status.lock().unwrap().clone()
    }

    /// Asks what the terminal showing `text` is about. The answer arrives on
    /// the returned channel; the model is loaded first if it is not already.
    pub fn summarize(&self, text: String) -> Receiver<Result<Summary, String>> {
        let (reply, answer) = mpsc::channel();
        self.shared.status.lock().unwrap().queued += 1;
        let _ = self.jobs.send(Job::Summarize { text, reply });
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
    fn run(mut self, queue: Receiver<Job>) {
        self.refresh();
        loop {
            match queue.recv_timeout(IDLE_CHECK) {
                Ok(Job::Summarize { text, reply }) => {
                    self.update(|status| status.queued = status.queued.saturating_sub(1));
                    let _ = reply.send(self.summarize(&text));
                    self.last_used = Instant::now();
                    self.ctx.request_repaint();
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.server.is_some() && self.last_used.elapsed() > UNLOAD_AFTER {
                        self.stop_server();
                    }
                    self.refresh();
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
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

    fn summarize(&mut self, text: &str) -> Result<Summary, String> {
        if let Err(error) = self.ensure_loaded() {
            self.set(State::Failed(error.clone()));
            return Err(error);
        }
        self.set(State::Working);
        let started = Instant::now();
        let result = complete(text);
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

fn complete(text: &str) -> Result<Summary, String> {
    let request = json!({
        "max_tokens": 300,
        "messages": [
            {"role": "system", "content": INSTRUCTIONS},
            {"role": "user", "content": text},
        ],
        // Holds the model to exactly these two fields.
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "summary",
                "strict": true,
                "schema": {
                    "type": "object",
                    "properties": {
                        "topic": {"type": "string"},
                        "needs_input": {"type": "boolean"},
                    },
                    "required": ["topic", "needs_input"],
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
    let content = body["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default();
    // A server that ignored the format still gives a usable topic.
    let (topic, needs_input) = match serde_json::from_str::<Value>(content) {
        Ok(answer) => (
            tidy(answer["topic"].as_str().unwrap_or_default()),
            answer["needs_input"].as_bool().unwrap_or(false),
        ),
        Err(_) => (tidy(content), false),
    };
    if topic.is_empty() {
        return Err("The model returned no summary".to_owned());
    }
    Ok(Summary { topic, needs_input })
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
