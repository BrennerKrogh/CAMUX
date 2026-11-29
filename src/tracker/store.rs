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
        /// The active camux pane, when camux was in front. Says which
        /// session the time belongs to when several share a folder.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane: Option<u32>,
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
    /// From this moment the session in `pane` is working on `task`, an id
    /// in [`Tasks`].
    Task { at: i64, pane: u32, task: u32 },
}

impl Record {
    pub fn at(&self) -> i64 {
        match self {
            Self::Active { start, .. } => *start,
            Self::Recap { at, .. } | Self::Message { at, .. } | Self::Task { at, .. } => *at,
        }
    }
}

/// A feature, bug or investigation that sessions are sorted into.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: u32,
    pub name: String,
    /// Set when this task was folded into another by renaming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<u32>,
    /// When a session was last sorted into it.
    pub last_used: i64,
}

/// Every task, kept across days in `tasks.json` so a feature keeps its name
/// from one day to the next.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tasks {
    next: u32,
    list: Vec<Task>,
}

/// Tasks older than this are no longer offered when sorting new activity.
const TASK_FRESH: i64 = 7 * clock::DAY;
/// How many tasks are offered at once; a short list keeps the choice easy.
const TASKS_OFFERED: usize = 20;

impl Tasks {
    pub fn load(directory: &Path) -> Self {
        fs::read(directory.join("tasks.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory)?;
        let temporary = directory.join("tasks.json.tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(self).map_err(io::Error::other)?)?;
        fs::rename(temporary, directory.join("tasks.json"))
    }

    /// The task `id` stands for now, following any merges.
    pub fn resolve(&self, id: u32) -> Option<&Task> {
        let mut task = self.list.iter().find(|task| task.id == id)?;
        // Merges cannot loop, but a damaged file might; stop after a few hops.
        for _ in 0..8 {
            match task.merged_into {
                Some(next) => task = self.list.iter().find(|task| task.id == next)?,
                None => break,
            }
        }
        Some(task)
    }

    /// Tasks to offer when sorting new activity: recent ones, newest first.
    pub fn offered(&self, now: i64) -> Vec<&Task> {
        let mut recent: Vec<&Task> = self
            .list
            .iter()
            .filter(|task| task.merged_into.is_none() && now - task.last_used <= TASK_FRESH)
            .collect();
        recent.sort_by_key(|task| std::cmp::Reverse(task.last_used));
        recent.truncate(TASKS_OFFERED);
        recent
    }

    fn named(&self, name: &str) -> Option<u32> {
        self.list
            .iter()
            .find(|task| task.merged_into.is_none() && task.name.eq_ignore_ascii_case(name))
            .map(|task| task.id)
    }

    /// The task called `name`, created if there is none.
    pub fn named_or_new(&mut self, name: &str, now: i64) -> u32 {
        if let Some(id) = self.named(name) {
            return id;
        }
        self.next += 1;
        self.list.push(Task {
            id: self.next,
            name: name.to_owned(),
            merged_into: None,
            last_used: now,
        });
        self.next
    }

    pub fn touch(&mut self, id: u32, now: i64) {
        if let Some(task) = self.list.iter_mut().find(|task| task.id == id) {
            task.last_used = now;
        }
    }

    /// Renames task `id`. If another task already has that name, `id` is
    /// folded into it instead, so its time is counted there.
    pub fn rename(&mut self, id: u32, name: &str) {
        let name = name.trim();
        let Some(id) = self.resolve(id).map(|task| task.id) else {
            return;
        };
        if name.is_empty() {
            return;
        }
        let other = self.named(name).filter(|other| *other != id);
        if let Some(task) = self.list.iter_mut().find(|task| task.id == id) {
            match other {
                Some(other) => task.merged_into = Some(other),
                None => task.name = name.to_owned(),
            }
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
