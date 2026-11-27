//! Where the tracker's facts come from: the system's input idle time, the
//! frontmost app, git and GitHub for what a directory is working on, and the
//! conversation logs Claude Code and Codex keep on disk.

use std::collections::HashMap;
use std::fs;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::github::gh_executable;
use crate::workspace::process_directory;

use super::clock;
use super::store::{Agent, PullRequest, Work};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
}

/// Seconds since the last keyboard, mouse, trackpad or scroll input anywhere
/// on the system. Needs no permission.
pub fn idle_seconds() -> f64 {
    const COMBINED_SESSION_STATE: i32 = 0;
    const ANY_INPUT_EVENT: u32 = u32::MAX;
    // SAFETY: a pure query with no pointers involved.
    unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, ANY_INPUT_EVENT) }
}

/// Name of the frontmost app, as the Dock shows it.
pub fn front_app() -> Option<String> {
    let front = run(
        "/usr/bin/lsappinfo",
        &["front"],
        None,
        Duration::from_secs(2),
    )?;
    let info = run(
        "/usr/bin/lsappinfo",
        &["info", "-only", "name", front.trim()],
        None,
        Duration::from_secs(2),
    )?;
    // `"LSDisplayName"="Google Chrome"`
    let name = info.rsplit_once('=')?.1.trim().trim_matches('"');
    (!name.is_empty()).then(|| name.to_owned())
}

/// Runs a program and returns what it printed, or `None` if it failed or
/// took longer than `timeout`.
fn run(
    program: &str,
    args: &[&str],
    directory: Option<&Path>,
    timeout: Duration,
) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => break,
            Some(_) => return None,
            None if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    Some(output)
}

/// How long a directory's branch is trusted before asking git again.
const GIT_FRESH: Duration = Duration::from_secs(30);
/// How long a branch's pull request (or the lack of one) is trusted before
/// asking GitHub again.
const PR_FRESH: Duration = Duration::from_secs(10 * 60);

struct Checkout {
    top: PathBuf,
    branch: Option<String>,
}

/// Works out, with caching, which repository, branch and pull request a
/// directory belongs to.
#[derive(Default)]
pub struct Context {
    checkouts: HashMap<PathBuf, (Instant, Option<Checkout>)>,
    prs: HashMap<(PathBuf, String), (Instant, Option<PullRequest>)>,
}

impl Context {
    /// What the process `pid` is working on, judged by its directory.
    pub fn for_pid(&mut self, pid: u32) -> Option<Work> {
        let directory = process_directory(pid)?;
        Some(self.for_directory(&directory, None))
    }

    /// What `directory` is working on. `branch` is the branch an agent
    /// recorded at the time, which beats asking git now.
    pub fn for_directory(&mut self, directory: &Path, branch: Option<&str>) -> Work {
        let mut work = Work {
            directory: Some(directory.to_string_lossy().into_owned()),
            ..Work::default()
        };
        let Some(checkout) = self.checkout(directory) else {
            return work;
        };
        let top = checkout.top.clone();
        work.repo = top
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        work.branch = branch
            .filter(|branch| *branch != "HEAD" && !branch.is_empty())
            .map(str::to_owned)
            .or_else(|| checkout.branch.clone());
        if let Some(branch) = work.branch.clone() {
            work.pr = self.pull_request(&top, &branch);
        }
        work
    }

    fn checkout(&mut self, directory: &Path) -> Option<&Checkout> {
        let stale = self
            .checkouts
            .get(directory)
            .is_none_or(|(when, _)| when.elapsed() > GIT_FRESH);
        if stale {
            let checkout = directory
                .is_dir()
                .then(|| read_checkout(directory))
                .flatten();
            self.checkouts
                .insert(directory.to_owned(), (Instant::now(), checkout));
        }
        self.checkouts.get(directory)?.1.as_ref()
    }

    fn pull_request(&mut self, top: &Path, branch: &str) -> Option<PullRequest> {
        if ["main", "master", "develop", "HEAD"].contains(&branch) {
            return None;
        }
        let key = (top.to_owned(), branch.to_owned());
        let stale = self
            .prs
            .get(&key)
            .is_none_or(|(when, _)| when.elapsed() > PR_FRESH);
        if stale {
            let pr = read_pull_request(top, branch);
            self.prs.insert(key.clone(), (Instant::now(), pr));
        }
        self.prs.get(&key)?.1.clone()
    }
}

fn read_checkout(directory: &Path) -> Option<Checkout> {
    let directory = directory.to_str()?;
    let output = run(
        "/usr/bin/git",
        &[
            "-C",
            directory,
            "rev-parse",
            "--show-toplevel",
            "--abbrev-ref",
            "HEAD",
        ],
        None,
        Duration::from_secs(3),
    )?;
    let mut lines = output.lines();
    let top = PathBuf::from(lines.next()?.trim());
    let branch = lines
        .next()
        .map(str::trim)
        .filter(|branch| !branch.is_empty() && *branch != "HEAD")
        .map(str::to_owned);
    Some(Checkout { top, branch })
}

fn read_pull_request(top: &Path, branch: &str) -> Option<PullRequest> {
    let output = run(
        gh_executable(),
        &["pr", "view", branch, "--json", "number,title,url"],
        Some(top),
        Duration::from_secs(10),
    )?;
    let value: Value = serde_json::from_str(&output).ok()?;
    Some(PullRequest {
        number: value["number"].as_u64()?,
        title: value["title"].as_str()?.to_owned(),
        url: value["url"].as_str()?.to_owned(),
    })
}

/// A message found in an agent's log.
pub struct FoundMessage {
    pub at: i64,
    pub id: String,
    pub agent: Agent,
    pub session: String,
    pub directory: Option<PathBuf>,
    pub branch: Option<String>,
    pub text: String,
}

/// Longest message kept, in characters.
const MAX_MESSAGE: usize = 4000;

/// Reads new lines from the agents' logs as they are written.
#[derive(Default)]
pub struct Scanner {
    /// How far each log has been read.
    offsets: HashMap<PathBuf, u64>,
    /// Codex conversation id to the directory it runs in.
    codex_directories: HashMap<String, Option<PathBuf>>,
}

impl Scanner {
    /// Messages written since the last scan. Logs seen for the first time
    /// are read from the start, keeping messages at or after `since`.
    pub fn scan(&mut self, since: i64) -> Vec<FoundMessage> {
        let Some(home) = std::env::home_dir() else {
            return Vec::new();
        };
        let mut found = Vec::new();
        self.scan_claude(&home.join(".claude/projects"), since, &mut found);
        self.scan_codex(&home.join(".codex"), since, &mut found);
        found.retain(|message| message.at >= since);
        found.sort_by_key(|message| message.at);
        found
    }

    /// Complete lines added to `path` since it was last read.
    fn new_lines(&mut self, path: &Path, since: i64) -> Vec<String> {
        let Ok(metadata) = fs::metadata(path) else {
            return Vec::new();
        };
        let offset = match self.offsets.get(path) {
            Some(&offset) => offset,
            None => {
                let modified = metadata.modified().map_or(0, seconds);
                if modified < since {
                    // Nothing new in it; read only what is added from now on.
                    self.offsets.insert(path.to_owned(), metadata.len());
                    return Vec::new();
                }
                0
            }
        };
        // Rewritten or truncated: start again.
        let offset = if metadata.len() < offset { 0 } else { offset };
        if metadata.len() == offset {
            return Vec::new();
        }
        let Ok(mut file) = fs::File::open(path) else {
            return Vec::new();
        };
        let mut bytes = Vec::new();
        if file.seek(SeekFrom::Start(offset)).is_err() || file.read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        // A line still being written is left for the next scan.
        let Some(end) = bytes.iter().rposition(|&byte| byte == b'\n') else {
            return Vec::new();
        };
        self.offsets
            .insert(path.to_owned(), offset + end as u64 + 1);
        String::from_utf8_lossy(&bytes[..end])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn scan_claude(&mut self, projects: &Path, since: i64, found: &mut Vec<FoundMessage>) {
        let Ok(projects) = fs::read_dir(projects) else {
            return;
        };
        for project in projects.flatten() {
            let Ok(logs) = fs::read_dir(project.path()) else {
                continue;
            };
            for log in logs.flatten() {
                let path = log.path();
                if path
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
                {
                    for line in self.new_lines(&path, since) {
                        found.extend(claude_message(&line));
                    }
                }
            }
        }
    }

    fn scan_codex(&mut self, codex: &Path, since: i64, found: &mut Vec<FoundMessage>) {
        for line in self.new_lines(&codex.join("history.jsonl"), since) {
            let Ok(entry) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let (Some(session), Some(at), Some(text)) = (
                entry["session_id"].as_str(),
                entry["ts"].as_i64(),
                entry["text"].as_str(),
            ) else {
                continue;
            };
            let text = text.trim();
            if text.is_empty() || at < since {
                continue;
            }
            let mut hasher = DefaultHasher::new();
            text.hash(&mut hasher);
            let directory = self.codex_directory(&codex.join("sessions"), session);
            found.push(FoundMessage {
                at,
                id: format!("codex:{session}:{at}:{:x}", hasher.finish()),
                agent: Agent::Codex,
                session: session.to_owned(),
                directory,
                branch: None,
                text: shorten(text),
            });
        }
    }

    /// The directory a Codex conversation runs in, from the first line of
    /// its log under `sessions/YYYY/MM/DD/`.
    fn codex_directory(&mut self, sessions: &Path, session: &str) -> Option<PathBuf> {
        if let Some(directory) = self.codex_directories.get(session) {
            return directory.clone();
        }
        let directory = find_file(sessions, &format!("{session}.jsonl"), 3)
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|log| {
                let first: Value = serde_json::from_str(log.lines().next()?).ok()?;
                first["payload"]["cwd"].as_str().map(PathBuf::from)
            });
        self.codex_directories
            .insert(session.to_owned(), directory.clone());
        directory
    }
}

/// A file whose name ends with `suffix`, up to `depth` directories down.
fn find_file(directory: &Path, suffix: &str, depth: usize) -> Option<PathBuf> {
    for entry in fs::read_dir(directory).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0
                && let Some(found) = find_file(&path, suffix, depth - 1)
            {
                return Some(found);
            }
        } else if entry.file_name().to_string_lossy().ends_with(suffix) {
            return Some(path);
        }
    }
    None
}

/// A message the user typed, from one line of a Claude Code conversation
/// log. Tool results, commands and other entries yield `None`.
fn claude_message(line: &str) -> Option<FoundMessage> {
    // Most lines are not user messages; skip them without parsing.
    if !line.contains(r#""type":"user""#) {
        return None;
    }
    let entry: Value = serde_json::from_str(line).ok()?;
    if entry["type"] != "user"
        || entry["isSidechain"] == true
        || entry["isMeta"] == true
        || entry["origin"]["kind"]
            .as_str()
            .is_some_and(|kind| kind != "human")
    {
        return None;
    }
    let text = entry["message"]["content"].as_str()?.trim();
    // `<command-name>`, `<local-command-stdout>` and similar are not typed.
    if text.is_empty() || text.starts_with('<') {
        return None;
    }
    Some(FoundMessage {
        at: clock::parse_iso(entry["timestamp"].as_str()?)?,
        id: format!("claude:{}", entry["uuid"].as_str()?),
        agent: Agent::Claude,
        session: entry["sessionId"].as_str()?.to_owned(),
        directory: entry["cwd"].as_str().map(PathBuf::from),
        branch: entry["gitBranch"].as_str().map(str::to_owned),
        text: shorten(text),
    })
}

fn shorten(text: &str) -> String {
    match text.char_indices().nth(MAX_MESSAGE) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

/// Seconds since 1970 for a file time.
fn seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}
