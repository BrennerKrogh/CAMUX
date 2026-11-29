//! Time and task tracking: when the user is active, what they work on, and
//! what they ask their coding agents to do.
//!
//! Three kinds of record are kept, one file per day under `~/.camux/tracker`
//! (see [`store`]):
//! - active time, from system-wide keyboard and pointer input, split by the
//!   frontmost app and, inside camux, by the active pane's pull request;
//! - recaps, the Inkling summary of a terminal each time it settles;
//! - messages the user sends to Claude Code and Codex, read from their logs.
//!
//! Messages are kept with the work they were about so that recurring
//! requests ("check the review on PR #n") can later be matched to the events
//! that prompt them and answered automatically.

pub(crate) mod clock;
pub mod panel;
mod report;
mod sources;
mod store;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::inkling::{Assignment, Inkling};
use sources::{Context, Scanner};
use store::{Record, Tasks, Work};

/// How often input activity is sampled.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
/// Input this recent means the user is at the computer.
const IDLE_LIMIT: f64 = 60.0;
/// How often the agents' logs are checked for new messages.
const SCAN_INTERVAL: Duration = Duration::from_secs(15);
/// How far back messages are compared to find recurring ones.
const HISTORY_DAYS: i64 = 14;
/// How often the worker looks for the model's answer while one is awaited.
const ANSWER_POLL: Duration = Duration::from_millis(500);
/// Messages longer than this are not compared for recurrence.
const PATTERN_WORDS: usize = 24;

/// A summary the recap agent wrote for a pane.
pub struct Recap {
    pub pane: u32,
    /// The pane's foreground process, to find what it is working on.
    pub pid: Option<u32>,
    pub title: String,
    pub summary: String,
}

/// A request the user has sent more than once, numbers and links aside.
#[derive(Clone, Debug)]
pub struct Recurring {
    pub example: String,
    pub count: usize,
    pub last: i64,
}

enum Job {
    Recap(Recap),
    /// Rename a task, or fold it into the task that already has the name.
    Rename(u32, String),
    /// Write what is held in memory, then reply.
    Flush(Sender<()>),
}

#[derive(Default)]
struct State {
    /// Start of the day `records` belong to.
    day: i64,
    /// Today's records, as written to disk.
    records: Vec<Record>,
    /// Activity in the current minute, not yet written.
    pending: Vec<Record>,
    recurring: Vec<Recurring>,
    /// The tasks sessions are sorted into.
    tasks: Tasks,
}

struct Shared {
    state: Mutex<State>,
    /// Bumped whenever `state` changes.
    version: AtomicU64,
    /// Foreground process of the active pane, or 0.
    active_pid: AtomicU32,
    /// The active pane, or 0.
    active_pane: AtomicU32,
    /// Whether the camux window is in front.
    camux_front: AtomicBool,
}

/// Handle to the tracker. Cheap to clone.
#[derive(Clone)]
pub struct Tracker {
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    directory: PathBuf,
}

impl Tracker {
    /// Starts tracking. `None` without a home directory to keep records in.
    /// With `inkling`, each session's activity is sorted into tasks.
    pub fn start(ctx: &egui::Context, inkling: Option<Inkling>) -> Option<Self> {
        let directory = std::env::home_dir()?.join(".camux").join("tracker");
        Some(Self::start_in(ctx, directory, inkling))
    }

    /// Starts tracking with records kept in `directory`.
    fn start_in(ctx: &egui::Context, directory: PathBuf, inkling: Option<Inkling>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            version: AtomicU64::new(0),
            active_pid: AtomicU32::new(0),
            active_pane: AtomicU32::new(0),
            camux_front: AtomicBool::new(true),
        });
        let (jobs, queue) = mpsc::channel();
        let worker = Worker {
            shared: Arc::clone(&shared),
            ctx: ctx.clone(),
            directory: directory.clone(),
            context: Context::default(),
            scanner: Scanner::default(),
            seen: HashSet::new(),
            history: Vec::new(),
            last_sample: Instant::now(),
            minute: 0,
            bucket: Vec::new(),
            next_scan: Instant::now(),
            inkling,
            tasks: Tasks::default(),
            unsorted: VecDeque::new(),
            awaited: None,
            pane_task: HashMap::new(),
        };
        if let Some(inkling) = &worker.inkling {
            report::backfill(ctx, inkling.clone(), directory.clone());
        }
        std::thread::spawn(move || worker.run(queue));
        Self {
            shared,
            jobs,
            directory,
        }
    }

    /// Tells the tracker what the user is looking at. Cheap; call every frame.
    pub fn observe(&self, active_pid: Option<u32>, active_pane: Option<u32>, camux_front: bool) {
        self.shared
            .active_pid
            .store(active_pid.unwrap_or(0), Ordering::Relaxed);
        self.shared
            .active_pane
            .store(active_pane.unwrap_or(0), Ordering::Relaxed);
        self.shared.camux_front.store(camux_front, Ordering::Relaxed);
    }

    pub fn recap(&self, recap: Recap) {
        let _ = self.jobs.send(Job::Recap(recap));
    }

    /// Writes the current minute's activity. Call when the app quits.
    pub fn shutdown(&self) {
        let (done, wait) = mpsc::channel();
        if self.jobs.send(Job::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(Duration::from_secs(2));
        }
    }

    fn version(&self) -> u64 {
        self.shared.version.load(Ordering::Acquire)
    }

    fn today(&self) -> i64 {
        clock::day_start(clock::now())
    }

    /// Every record of the day starting at `day`, including activity not yet
    /// written.
    fn records(&self, day: i64) -> Vec<Record> {
        {
            let state = self.shared.state.lock().unwrap();
            if state.day == day {
                return state.records.iter().chain(&state.pending).cloned().collect();
            }
        }
        store::load_day(&self.directory, day)
    }

    fn recurring(&self) -> Vec<Recurring> {
        self.shared.state.lock().unwrap().recurring.clone()
    }

    fn tasks(&self) -> Tasks {
        self.shared.state.lock().unwrap().tasks.clone()
    }

    /// Renames a task. Giving it the name of another task folds the two
    /// together.
    fn rename_task(&self, id: u32, name: String) {
        let _ = self.jobs.send(Job::Rename(id, name));
    }
}

/// A description waiting to be sorted into a task.
struct Unsorted {
    pane: u32,
    summary: String,
}

/// A question put to the model and not yet answered.
struct Awaited {
    pane: u32,
    summary: String,
    /// Ids of the tasks offered, in the order they were numbered.
    offered: Vec<u32>,
    answer: Receiver<Result<Assignment, String>>,
}

struct Worker {
    shared: Arc<Shared>,
    ctx: egui::Context,
    directory: PathBuf,
    context: Context,
    scanner: Scanner,
    /// Ids of the messages already recorded today.
    seen: HashSet<String>,
    /// Recent messages, for finding recurring ones.
    history: Vec<(i64, String)>,
    last_sample: Instant,
    /// Start of the minute `bucket` collects.
    minute: i64,
    /// Active seconds this minute, by app, work and pane.
    bucket: Vec<(String, Option<Work>, Option<u32>, u32)>,
    next_scan: Instant,
    /// The model that sorts activity into tasks, when there is one.
    inkling: Option<Inkling>,
    tasks: Tasks,
    /// Descriptions not yet sorted, oldest first.
    unsorted: VecDeque<Unsorted>,
    awaited: Option<Awaited>,
    /// The task each pane was last sorted into.
    pane_task: HashMap<u32, u32>,
}

impl Worker {
    fn run(mut self, queue: Receiver<Job>) {
        self.load();
        loop {
            let mut wait = SAMPLE_INTERVAL.saturating_sub(self.last_sample.elapsed());
            if self.awaited.is_some() {
                wait = wait.min(ANSWER_POLL);
            }
            match queue.recv_timeout(wait) {
                Ok(Job::Recap(recap)) => self.record_recap(recap),
                Ok(Job::Rename(id, name)) => {
                    self.tasks.rename(id, &name);
                    self.tasks_changed();
                }
                Ok(Job::Flush(done)) => {
                    self.flush();
                    let _ = done.send(());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.flush();
                    return;
                }
            }
            self.sort_into_tasks();
            if self.last_sample.elapsed() >= SAMPLE_INTERVAL {
                self.sample();
            }
            if Instant::now() >= self.next_scan {
                self.scan();
            }
        }
    }

    /// Reads today's records and recent messages back from disk.
    fn load(&mut self) {
        let today = clock::day_start(clock::now());
        let records = store::load_day(&self.directory, today);
        for day in (1..HISTORY_DAYS).rev() {
            let earlier = store::load_day(&self.directory, clock::shift_day(today, -day));
            self.remember(&earlier);
        }
        self.remember(&records);
        self.tasks = Tasks::load(&self.directory);
        for record in &records {
            if let Record::Task { pane, task, .. } = record {
                self.pane_task.insert(*pane, *task);
            }
        }
        let mut state = self.shared.state.lock().unwrap();
        state.day = today;
        state.tasks = self.tasks.clone();
        state.records = records;
        state.recurring = recurring(&self.history);
        drop(state);
        self.changed();
    }

    /// Adds the messages among `records` to the history and the seen set.
    fn remember(&mut self, records: &[Record]) {
        for record in records {
            if let Record::Message { at, id, text, .. } = record {
                self.seen.insert(id.clone());
                self.history.push((*at, text.clone()));
            }
        }
    }

    fn changed(&self) {
        self.shared.version.fetch_add(1, Ordering::AcqRel);
        self.ctx.request_repaint();
    }

    /// Saves the task list and shows it to the panel.
    fn tasks_changed(&mut self) {
        let _ = self.tasks.save(&self.directory);
        self.shared.state.lock().unwrap().tasks = self.tasks.clone();
        self.changed();
    }

    /// Collects the model's answer if one has arrived, and puts the next
    /// waiting description to it. One question at a time, so each sees the
    /// tasks the last one may have added.
    fn sort_into_tasks(&mut self) {
        if let Some(awaited) = &self.awaited {
            match awaited.answer.try_recv() {
                Ok(answer) => {
                    let awaited = self.awaited.take().expect("checked above");
                    // A failed answer leaves the session on its previous task.
                    if let Ok(answer) = answer {
                        self.assign(awaited, answer);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.awaited = None,
            }
        }
        let Some(inkling) = &self.inkling else {
            self.unsorted.clear();
            return;
        };
        let Some(next) = self.unsorted.pop_front() else {
            return;
        };
        let offered = self.tasks.offered(clock::now());
        let names: Vec<String> = offered.iter().map(|task| task.name.clone()).collect();
        let ids: Vec<u32> = offered.iter().map(|task| task.id).collect();
        let previous = self
            .pane_task
            .get(&next.pane)
            .and_then(|task| self.tasks.resolve(*task))
            .and_then(|task| ids.iter().position(|id| *id == task.id));
        self.awaited = Some(Awaited {
            answer: inkling.assign_task(&names, previous, &next.summary),
            pane: next.pane,
            summary: next.summary,
            offered: ids,
        });
    }

    /// Records which task the model put a description in.
    fn assign(&mut self, awaited: Awaited, answer: Assignment) {
        let now = clock::now();
        let task = match answer.task.checked_sub(1).and_then(|index| awaited.offered.get(index)) {
            Some(task) => *task,
            None => {
                // An unusable name falls back to the description itself.
                let name = if answer.new_name.trim().is_empty() {
                    awaited.summary.as_str()
                } else {
                    answer.new_name.trim()
                };
                self.tasks.named_or_new(name, now)
            }
        };
        self.tasks.touch(task, now);
        self.pane_task.insert(awaited.pane, task);
        self.tasks_changed();
        self.add(vec![Record::Task {
            at: now,
            pane: awaited.pane,
            task,
        }]);
    }

    /// Writes `records` and adds them to today's.
    fn add(&mut self, records: Vec<Record>) {
        if records.is_empty() {
            return;
        }
        let _ = store::append(&self.directory, &records);
        let today = clock::day_start(clock::now());
        let mut state = self.shared.state.lock().unwrap();
        if state.day != today {
            // A new day: what was just written is in its file.
            state.day = today;
            state.records = store::load_day(&self.directory, today);
        } else {
            state
                .records
                .extend(records.into_iter().filter(|record| clock::day_start(record.at()) == today));
        }
        drop(state);
        self.changed();
    }

    fn sample(&mut self) {
        let elapsed = self.last_sample.elapsed();
        self.last_sample = Instant::now();
        let now = clock::now();
        let minute = now - now.rem_euclid(60);
        if minute != self.minute {
            self.flush();
            self.minute = minute;
        }
        // A long gap means the computer slept; that was not active time.
        if elapsed > SAMPLE_INTERVAL * 3 || sources::idle_seconds() >= IDLE_LIMIT {
            return;
        }

        let (app, work, pane) = if self.shared.camux_front.load(Ordering::Relaxed) {
            let pid = self.shared.active_pid.load(Ordering::Relaxed);
            let work = (pid != 0).then(|| self.context.for_pid(pid)).flatten();
            let pane = self.shared.active_pane.load(Ordering::Relaxed);
            ("camux".to_owned(), work, (pane != 0).then_some(pane))
        } else {
            (
                sources::front_app().unwrap_or_else(|| "Other".to_owned()),
                None,
                None,
            )
        };
        let seconds = elapsed.as_secs_f64().round() as u32;
        match self.bucket.iter_mut().find(|(bucket_app, bucket_work, bucket_pane, _)| {
            *bucket_app == app && *bucket_work == work && *bucket_pane == pane
        }) {
            Some((_, _, _, total)) => *total = (*total + seconds).min(60),
            None => self.bucket.push((app, work, pane, seconds.min(60))),
        }

        let pending = self.bucket_records();
        self.shared.state.lock().unwrap().pending = pending;
        self.changed();
    }

    fn bucket_records(&self) -> Vec<Record> {
        self.bucket
            .iter()
            .map(|(app, work, pane, seconds)| Record::Active {
                start: self.minute,
                seconds: *seconds,
                app: app.clone(),
                work: work.clone(),
                pane: *pane,
            })
            .collect()
    }

    /// Writes the current minute's activity.
    fn flush(&mut self) {
        let records = self.bucket_records();
        self.bucket.clear();
        self.shared.state.lock().unwrap().pending.clear();
        self.add(records);
    }

    fn record_recap(&mut self, recap: Recap) {
        self.unsorted.push_back(Unsorted {
            pane: recap.pane,
            summary: recap.summary.clone(),
        });
        let work = recap.pid.and_then(|pid| self.context.for_pid(pid));
        self.add(vec![Record::Recap {
            at: clock::now(),
            pane: recap.pane,
            title: recap.title,
            work,
            summary: recap.summary,
        }]);
    }

    /// Records messages sent to the agents since the last scan.
    fn scan(&mut self) {
        self.next_scan = Instant::now() + SCAN_INTERVAL;
        let today = clock::day_start(clock::now());
        let mut records = Vec::new();
        for message in self.scanner.scan(today) {
            if !self.seen.insert(message.id.clone()) {
                continue;
            }
            let work = message
                .directory
                .as_deref()
                .map(|directory| {
                    self.context
                        .for_directory(directory, message.branch.as_deref())
                })
                .unwrap_or_default();
            self.history.push((message.at, message.text.clone()));
            records.push(Record::Message {
                at: message.at,
                id: message.id,
                agent: message.agent,
                session: message.session,
                work,
                text: message.text,
            });
        }
        if records.is_empty() {
            return;
        }
        let found = recurring(&self.history);
        self.shared.state.lock().unwrap().recurring = found;
        self.add(records);
    }
}

/// Requests made at least twice, most frequent first.
fn recurring(history: &[(i64, String)]) -> Vec<Recurring> {
    let mut groups: HashMap<String, Recurring> = HashMap::new();
    for (at, text) in history {
        let Some(pattern) = pattern(text) else {
            continue;
        };
        let group = groups.entry(pattern).or_insert_with(|| Recurring {
            example: text.clone(),
            count: 0,
            last: *at,
        });
        group.count += 1;
        if *at >= group.last {
            group.last = *at;
            group.example = text.clone();
        }
    }
    let mut found: Vec<Recurring> = groups.into_values().filter(|group| group.count > 1).collect();
    found.sort_by(|a, b| b.count.cmp(&a.count).then(b.last.cmp(&a.last)));
    found.truncate(12);
    found
}

/// The shape of a short request: lower case, with numbers and links
/// replaced, so "review pr 1415" and "review PR 1355" match. Long messages
/// yield `None`.
fn pattern(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() || words.len() > PATTERN_WORDS {
        return None;
    }
    let tokens: Vec<String> = words
        .iter()
        .map(|word| {
            let word = word.to_lowercase();
            if word.contains("://") {
                return "<link>".to_owned();
            }
            let word = word.trim_matches(|c: char| !c.is_alphanumeric());
            if word.chars().any(|c| c.is_ascii_digit())
                && word.chars().all(|c| c.is_ascii_digit() || "#.-/".contains(c))
            {
                "<n>".to_owned()
            } else {
                word.to_owned()
            }
        })
        .filter(|token| !token.is_empty())
        .collect();
    (!tokens.is_empty()).then(|| tokens.join(" "))
}
