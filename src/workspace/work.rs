//! Works out which folder of its project a session has most recently been
//! working in.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// How much of the end of a Claude Code transcript is read. Recent edits are
/// what matter, and transcripts grow to many megabytes.
const TRANSCRIPT_TAIL: u64 = 4 * 1024 * 1024;
/// Claude Code tools that change a file.
const EDITING_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
/// How many path-like words on screen are checked against the disk.
const SCREEN_CANDIDATES: usize = 200;

/// The folder under `root` holding the file the session last worked on.
///
/// For Claude Code, `claude_session` names the conversation and its
/// transcript under `claude_projects` gives the last file edited. For any
/// other program, or if the transcript has nothing, the last file named in
/// `screen` that exists under `root` is used.
pub fn latest_folder(
    root: &Path,
    claude_session: Option<&str>,
    claude_projects: &Path,
    screen: &str,
) -> Option<PathBuf> {
    claude_session
        .and_then(|session| from_transcript(claude_projects, session, root))
        .or_else(|| from_screen(screen, root))
}

/// The folder of the last file a Claude Code conversation edited.
fn from_transcript(projects: &Path, session: &str, root: &Path) -> Option<PathBuf> {
    // Transcripts are filed under a folder named after the project.
    let transcript = std::fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|project| project.path().join(format!("{session}.jsonl")))
        .find(|path| path.is_file())?;

    let mut file = File::open(transcript).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(TRANSCRIPT_TAIL)))
        .ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail);

    // Newest entry first. A first line cut in half simply fails to parse.
    tail.lines()
        .rev()
        .filter(|line| line.contains("\"tool_use\"") && line.contains("\"file_path\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|entry| {
            entry["message"]["content"]
                .as_array()?
                .iter()
                .rev()
                .filter(|item| {
                    item["type"] == "tool_use"
                        && item["name"]
                            .as_str()
                            .is_some_and(|name| EDITING_TOOLS.contains(&name))
                })
                .filter_map(|item| item["input"]["file_path"].as_str())
                .find_map(|path| folder_within(Path::new(path), root))
        })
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
