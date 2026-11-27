//! What the tracker records, and the files it keeps them in: one JSON line
//! per record, one file per local day, under `~/.camux/tracker`.

use std::fs;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::clock;

/// What the user was working on: a directory, and the repository, branch
/// and pull request it belongs to when those are known.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Work {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// Name of the repository's top directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PullRequest>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
}

impl Work {
    /// Short name for lists: the pull request, else repository and branch,
    /// else the directory.
    pub fn label(&self) -> String {
        if let Some(pr) = &self.pr {
            return format!("#{} {}", pr.number, pr.title);
        }
        match (&self.repo, &self.branch) {
            (Some(repo), Some(branch)) => format!("{repo} · {branch}"),
            (Some(repo), None) => repo.clone(),
            _ => self
                .directory
                .as_deref()
                .and_then(|directory| directory.rsplit('/').find(|part| !part.is_empty()))
                .unwrap_or("Terminal")
                .to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    /// Seconds of keyboard or pointer activity within one minute, all spent
    /// in one app on one piece of work.
    Active {
        /// Start of the minute.
        start: i64,
        seconds: u32,
        /// The frontmost app.
        app: String,
        /// What the active camux pane was on, when camux was in front.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work: Option<Work>,
    },
    /// The recap agent's summary of where a terminal session stands.
    Recap {
        at: i64,
        pane: u32,
        /// The terminal's title when the recap was written.
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work: Option<Work>,
        summary: String,
    },
    /// A message the user sent to a coding agent.
    Message {
        at: i64,
        /// Stable across rescans, so a message is recorded once.
        id: String,
        agent: Agent,
        /// The agent's conversation id.
        session: String,
        work: Work,
        text: String,
    },
}

impl Record {
    pub fn at(&self) -> i64 {
        match self {
            Self::Active { start, .. } => *start,
            Self::Recap { at, .. } | Self::Message { at, .. } => *at,
        }
    }
}

fn file_for(directory: &Path, at: i64) -> PathBuf {
    directory.join(format!("{}.jsonl", clock::day_key(at)))
}

/// Every record of the local day containing `day`. Lines that cannot be read
/// are skipped.
pub fn load_day(directory: &Path, day: i64) -> Vec<Record> {
    let Ok(file) = fs::File::open(file_for(directory, day)) else {
        return Vec::new();
    };
    io::BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str(&line).ok())
        .collect()
}

/// Adds `records` to the files of the days they fall on. The files are
/// readable only by the user: they hold messages and directory names.
pub fn append(directory: &Path, records: &[Record]) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let mut by_file: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for record in records {
        let path = file_for(directory, record.at());
        let mut line = serde_json::to_vec(record).map_err(io::Error::other)?;
        line.push(b'\n');
        match by_file.iter_mut().find(|(existing, _)| *existing == path) {
            Some((_, buffer)) => buffer.extend(line),
            None => by_file.push((path, line)),
        }
    }
    for (path, buffer) in by_file {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)?
            .write_all(&buffer)?;
    }
    Ok(())
}
