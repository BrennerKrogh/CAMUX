//! The workspace as saved to disk, so it can be rebuilt after camux or the
//! computer restarts.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::layout::{Node, PaneId};
use super::process::Resume;

/// Bumped when the format changes in a way older code cannot read.
const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedState {
    version: u32,
    pub active: PaneId,
    pub layout: Node,
    pub panes: Vec<SavedPane>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPane {
    pub id: PaneId,
    /// Directory the pane's shell starts in.
    pub directory: Option<PathBuf>,
    /// Program to bring back in the pane, if one was running.
    pub resume: Option<Resume>,
    /// GitHub links discovered while this pane was open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pull_requests: Vec<String>,
}

impl SavedState {
    pub fn new(active: PaneId, layout: Node, panes: Vec<SavedPane>) -> Self {
        Self {
            version: VERSION,
            active,
            layout,
            panes,
        }
    }

    /// Whether the parts agree with each other and are safe to act on.
    fn is_consistent(&self) -> bool {
        let in_layout = self.layout.panes();
        let unique: HashSet<PaneId> = in_layout.iter().copied().collect();
        let described: HashSet<PaneId> = self.panes.iter().map(|pane| pane.id).collect();
        self.version == VERSION
            && unique.len() == in_layout.len()
            && unique == described
            && described.len() == self.panes.len()
            && self.layout.has_valid_ratios()
            && self
                .panes
                .iter()
                .all(|pane| pane.resume.as_ref().is_none_or(Resume::is_safe))
    }
}

/// Reads a saved workspace. A missing, unreadable or inconsistent file yields
/// `None`: starting fresh is better than restoring something wrong.
pub fn load(path: &Path) -> Option<SavedState> {
    let state: SavedState = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    state.is_consistent().then_some(state)
}

/// Writes the workspace so that a crash mid-write leaves the previous file
/// intact. The file is readable only by the user: it names directories and
/// conversation ids.
pub fn save(path: &Path, state: &SavedState) -> io::Result<()> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    let temporary = path.with_extension("json.tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(state).map_err(io::Error::other)?)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::workspace::layout::Direction;

    const ID: &str = "cccde66a-bf9f-455f-a70e-2c2f82a3dd3c";

    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("camux-state-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        directory
    }

    fn two_panes() -> SavedState {
        let mut layout = Node::Pane(1);
        layout.split(1, 2, 3, Direction::Right);
        layout.set_ratio(3, 0.3);
        SavedState::new(
            2,
            layout,
            vec![
                SavedPane {
                    id: 1,
                    directory: Some(PathBuf::from("/work/project")),
                    resume: Some(Resume::Claude {
                        session: ID.to_owned(),
                    }),
                    pull_requests: vec!["https://github.com/acme/widgets/pull/3".to_owned()],
                },
                SavedPane {
                    id: 2,
                    directory: None,
                    resume: None,
                    pull_requests: Vec::new(),
                },
            ],
        )
    }

    #[test]
    fn a_saved_workspace_loads_back_unchanged() {
        let directory = scratch("round-trip");
        let path = directory.join("nested").join("state.json");
        let state = two_panes();
        save(&path, &state).unwrap();
        assert_eq!(load(&path), Some(state));

        // Only the user can read it, and no temporary file is left behind.
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn saving_replaces_the_previous_file() {
        let directory = scratch("replace");
        let path = directory.join("state.json");
        save(&path, &two_panes()).unwrap();
        let mut changed = two_panes();
        changed.active = 1;
        save(&path, &changed).unwrap();
        assert_eq!(load(&path).unwrap().active, 1);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn missing_or_damaged_files_are_ignored() {
        let directory = scratch("damaged");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("state.json");
        assert_eq!(load(&path), None);
        fs::write(&path, b"{ not json").unwrap();
        assert_eq!(load(&path), None);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn inconsistent_states_are_rejected() {
        // A pane in the layout with no description.
        let mut missing = two_panes();
        missing.panes.pop();
        assert!(!missing.is_consistent());

        // A description with no pane in the layout.
        let mut extra = two_panes();
        extra.panes.push(SavedPane {
            id: 9,
            directory: None,
            resume: None,
            pull_requests: Vec::new(),
        });
        assert!(!extra.is_consistent());

        let mut future = two_panes();
        future.version = VERSION + 1;
        assert!(!future.is_consistent());

        // An id that is not an id must never reach a shell.
        let mut hostile = two_panes();
        hostile.panes[0].resume = Some(Resume::Claude {
            session: "$(touch /tmp/pwned)".to_owned(),
        });
        assert!(!hostile.is_consistent());

        assert!(two_panes().is_consistent());
    }
}
