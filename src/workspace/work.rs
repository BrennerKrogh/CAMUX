//! Works out which folder of its project a session has most recently been
//! working in.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

/// Claude Code tools that change a file.
const EDITING_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
/// How many path-like words on screen are checked against the disk.
const SCREEN_CANDIDATES: usize = 200;

/// Which conversation a pane's program is, to find the files it edited.
pub enum Agent<'a> {
    Claude { session: &'a str },
    /// Without an id, the newest conversation started in the root is used.
    Codex { session: Option<&'a str> },
}

/// Where the agents keep their conversations.
pub struct Logs<'a> {
    pub claude_projects: &'a Path,
    pub codex_sessions: &'a Path,
}

/// The files an agent conversation has changed, most recent first, each
/// once. Paths are absolute.
pub fn edited_files(agent: &Agent, root: &Path, logs: &Logs) -> Vec<PathBuf> {
    let mut files = match agent {
        Agent::Claude { session } => from_transcript(logs.claude_projects, session),
        Agent::Codex { session } => from_rollout(logs.codex_sessions, *session, root),
    };
    let mut seen = std::collections::HashSet::new();
    files.retain(|file| seen.insert(file.clone()));
    files
}

/// Where an agent conversation is recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transcript {
    Claude(PathBuf),
    Codex(PathBuf),
}

/// The file recording `agent`'s conversation, if it can be found.
pub fn transcript(agent: &Agent, root: &Path, logs: &Logs) -> Option<Transcript> {
    match agent {
        Agent::Claude { session } => claude_transcript(logs.claude_projects, session)
            .map(Transcript::Claude),
        Agent::Codex { session } => {
            find_rollout(logs.codex_sessions, *session, root).map(Transcript::Codex)
        }
    }
}

fn claude_transcript(projects: &Path, session: &str) -> Option<PathBuf> {
    // Transcripts are filed under a folder named after the project.
    std::fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .map(|project| project.path().join(format!("{session}.jsonl")))
        .find(|path| path.is_file())
}

/// The folder under `root` holding the file the session last worked on:
/// the first of `edited` inside `root`, or else the last file named in
/// `screen` that exists under `root`.
pub fn latest_folder(root: &Path, edited: &[PathBuf], screen: &str) -> Option<PathBuf> {
    edited
        .iter()
        .find_map(|file| folder_within(file, root))
        .or_else(|| from_screen(screen, root))
}

/// What has been read of each log so far: logs only grow, so each pass
/// reads just the lines added since the last.
static SCANNED: Mutex<Option<HashMap<PathBuf, Scanned>>> = Mutex::new(None);

#[derive(Default)]
struct Scanned {
    /// Bytes read, always up to the end of a line.
    offset: u64,
    /// Files found, oldest first.
    files: Vec<PathBuf>,
}

/// The files `parse` finds in each line of the log at `path`, newest first.
/// `parse` gets the lines added since the last call, oldest first.
fn scan_log(path: &Path, parse: impl Fn(&str, &mut Vec<PathBuf>)) -> Vec<PathBuf> {
    let mut guard = SCANNED.lock().unwrap();
    let scanned = guard
        .get_or_insert_with(HashMap::new)
        .entry(path.to_path_buf())
        .or_default();
    if let Ok(mut file) = File::open(path)
        && let Ok(metadata) = file.metadata()
    {
        if metadata.len() < scanned.offset {
            // Replaced or cut short: start again.
            *scanned = Scanned::default();
        }
        if metadata.len() > scanned.offset
            && file.seek(SeekFrom::Start(scanned.offset)).is_ok()
        {
            let mut added = Vec::new();
            if file.read_to_end(&mut added).is_ok()
                && let Some(end) = added.iter().rposition(|&byte| byte == b'\n')
            {
                let added = String::from_utf8_lossy(&added[..=end]);
                for line in added.lines() {
                    parse(line, &mut scanned.files);
                }
                scanned.offset += end as u64 + 1;
            }
        }
    }
    scanned.files.iter().rev().cloned().collect()
}

/// Files a Claude Code conversation edited, newest first.
fn from_transcript(projects: &Path, session: &str) -> Vec<PathBuf> {
    // Transcripts are filed under a folder named after the project.
    let Some(transcript) = std::fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .map(|project| project.path().join(format!("{session}.jsonl")))
        .find(|path| path.is_file())
    else {
        return Vec::new();
    };
    scan_log(&transcript, |line, files| {
        if !line.contains("\"tool_use\"") || !line.contains("\"file_path\"") {
            return;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(content) = entry["message"]["content"].as_array() else {
            return;
        };
        files.extend(
            content
                .iter()
                .filter(|item| {
                    item["type"] == "tool_use"
                        && item["name"]
                            .as_str()
                            .is_some_and(|name| EDITING_TOOLS.contains(&name))
                })
                .filter_map(|item| item["input"]["file_path"].as_str())
                .map(PathBuf::from),
        );
    })
}

/// Files a Codex conversation patched, newest first.
fn from_rollout(sessions: &Path, session: Option<&str>, root: &Path) -> Vec<PathBuf> {
    let Some(rollout) = find_rollout(sessions, session, root) else {
        return Vec::new();
    };
    // Relative patch paths are against the conversation's folder.
    let base = rollout_directory(&rollout).unwrap_or_else(|| root.to_path_buf());
    scan_log(&rollout, |line, files| {
        if !line.contains("*** ") {
            return;
        }
        // Patches sit inside JSON strings, so their newlines are escaped.
        let mut in_line: Vec<(usize, PathBuf)> = Vec::new();
        for marker in ["*** Update File: ", "*** Add File: ", "*** Move to: "] {
            for (at, _) in line.match_indices(marker) {
                let rest = &line[at + marker.len()..];
                let end = rest.find(['\\', '"']).unwrap_or(rest.len());
                let path = rest[..end].trim();
                if !path.is_empty() {
                    in_line.push((at, base.join(path)));
                }
            }
        }
        in_line.sort_by_key(|(at, _)| *at);
        files.extend(in_line.into_iter().map(|(_, path)| path));
    })
}

/// The rollout of `session`, or the newest one started in `root` within the
/// last two days.
fn find_rollout(sessions: &Path, session: Option<&str>, root: &Path) -> Option<PathBuf> {
    let mut rollouts: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let days = recent_day_folders(sessions);
    for day in days {
        for entry in std::fs::read_dir(day).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            if !name.starts_with("rollout-") || !name.ends_with(".jsonl") {
                continue;
            }
            if let Some(session) = session {
                if name.ends_with(&format!("{session}.jsonl")) {
                    return Some(path);
                }
                continue;
            }
            if let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) {
                rollouts.push((modified, path));
            }
        }
    }
    rollouts.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    rollouts
        .into_iter()
        .map(|(_, path)| path)
        .find(|path| rollout_directory(path).as_deref() == Some(root))
}

/// The newest three `YYYY/MM/DD` folders, newest first.
fn recent_day_folders(sessions: &Path) -> Vec<PathBuf> {
    let children = |path: &Path| -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        found.sort();
        found.reverse();
        found
    };
    children(sessions)
        .iter()
        .flat_map(|year| children(year))
        .flat_map(|month| children(&month))
        .take(3)
        .collect()
}

/// The folder a Codex conversation runs in, from its first line.
fn rollout_directory(rollout: &Path) -> Option<PathBuf> {
    use std::io::BufRead as _;
    let mut first = String::new();
    std::io::BufReader::new(File::open(rollout).ok()?)
        .read_line(&mut first)
        .ok()?;
    let first: Value = serde_json::from_str(&first).ok()?;
    first["payload"]["cwd"].as_str().map(PathBuf::from)
}

/// The folder of the last file named on screen that exists under `root`.
fn from_screen(screen: &str, root: &Path) -> Option<PathBuf> {
    let home = std::env::home_dir();
    screen
        .split(|c: char| c.is_whitespace() || "()[]{}<>\"'`,;│".contains(c))
        .rev()
        .filter(|word| word.contains('/') && !word.contains("://"))
        .take(SCREEN_CANDIDATES)
        .find_map(|word| {
            // Drop a trailing line number or sentence punctuation.
            let word = word.split(':').next().unwrap_or(word);
            let word = word.trim_end_matches(['.', '…']);
            let path = match (word.strip_prefix("~/"), &home) {
                (Some(rest), Some(home)) => home.join(rest),
                _ if word.starts_with('/') => PathBuf::from(word),
                _ => root.join(word),
            };
            path.is_file().then(|| folder_within(&path, root)).flatten()
        })
}

/// The folder containing `file`, if `file` is inside `root`.
fn folder_within(file: &Path, root: &Path) -> Option<PathBuf> {
    let folder = file.parent()?;
    folder.starts_with(root).then(|| folder.to_path_buf())
}
