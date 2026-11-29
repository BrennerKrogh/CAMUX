//! The workspace as saved to disk, so it can be rebuilt after camux or the
//! computer restarts.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::slack::Pin as SlackPin;

use super::layout::{Node, PaneId};
use super::process::Resume;

/// Bumped when the format changes in a way older code cannot read.
const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedState {
    version: u32,
    pub active: PaneId,
    /// The main window's layout. `None` when everything is in other windows.
    #[serde(default)]
    pub layout: Option<Node>,
    pub panes: Vec<SavedPane>,
    /// The menus placed among the terminals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub menus: Vec<SavedMenu>,
    /// Windows besides the main one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<SavedWindow>,
}

/// A window besides the main one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    pub key: u32,
    pub layout: Node,
    /// Outer position and inner size in points: x, y, width, height.
    #[serde(default)]
    pub frame: Option<[f32; 4]>,
}

/// A menu's place in the layout. A closed menu keeps its place, so that it
/// comes back where it was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMenu {
    pub id: PaneId,
    /// Which menu, by its key.
    pub menu: String,
    #[serde(default)]
    pub hidden: bool,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slack_pins: Vec<SlackPin>,
}

impl SavedState {
    pub fn new(active: PaneId, layout: impl Into<Option<Node>>, panes: Vec<SavedPane>) -> Self {
        Self {
            version: VERSION,
            active,
            layout: layout.into(),
            panes,
            menus: Vec::new(),
            windows: Vec::new(),
        }
    }

    pub fn with_windows(mut self, windows: Vec<SavedWindow>) -> Self {
        self.windows = windows;
        self
    }

    pub fn with_menus(mut self, menus: Vec<SavedMenu>) -> Self {
        self.menus = menus;
        self
    }

    /// Whether the parts agree with each other and are safe to act on.
    fn is_consistent(&self) -> bool {
        let layouts: Vec<&Node> = self
            .layout
            .iter()
            .chain(self.windows.iter().map(|window| &window.layout))
            .collect();
        let in_layout: Vec<PaneId> = layouts.iter().flat_map(|layout| layout.panes()).collect();
        let window_keys: HashSet<u32> = self.windows.iter().map(|window| window.key).collect();
        let unique: HashSet<PaneId> = in_layout.iter().copied().collect();
        let described: HashSet<PaneId> = self
            .panes
            .iter()
            .map(|pane| pane.id)
            .chain(self.menus.iter().map(|menu| menu.id))
            .collect();
        let kinds: HashSet<&str> = self.menus.iter().map(|menu| menu.menu.as_str()).collect();
        self.version == VERSION
            && unique.len() == in_layout.len()
            && unique == described
            && described.len() == self.panes.len() + self.menus.len()
            && kinds.len() == self.menus.len()
            && !self.panes.is_empty()
            && layouts.iter().all(|layout| layout.has_valid_ratios())
            && window_keys.len() == self.windows.len()
            && window_keys.iter().all(|key| !unique.contains(key))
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
    write(path, state)
}

fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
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
    file.write_all(&serde_json::to_vec_pretty(value).map_err(io::Error::other)?)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

/// Keys above this would not leave room for a workspace's pane ids.
pub const MAX_KEY: u32 = 40_000;

/// The list of workspaces. Each workspace's terminals are saved in a file of
/// their own; this says which workspaces exist and what they are called.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedList {
    version: u32,
    /// Key of the workspace that was on screen.
    pub current: u32,
    /// Key the next new workspace gets. Keys are never used twice.
    pub next_key: u32,
    /// In tab order.
    pub workspaces: Vec<SavedWorkspace>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedWorkspace {
    pub key: u32,
    /// Empty until the user names the workspace.
    pub name: String,
}

impl SavedList {
    pub fn new(current: u32, next_key: u32, workspaces: Vec<SavedWorkspace>) -> Self {
        Self {
            version: VERSION,
            current,
            next_key,
            workspaces,
        }
    }

    fn is_consistent(&self) -> bool {
        let keys: HashSet<u32> = self.workspaces.iter().map(|saved| saved.key).collect();
        self.version == VERSION
            && !self.workspaces.is_empty()
            && keys.len() == self.workspaces.len()
            && self.next_key <= MAX_KEY
            && keys.iter().all(|key| *key < self.next_key)
    }
}

/// Reads the list of workspaces; `None` if it is missing or unusable.
pub fn load_list(path: &Path) -> Option<SavedList> {
    let list: SavedList = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    list.is_consistent().then_some(list)
}

pub fn save_list(path: &Path, list: &SavedList) -> io::Result<()> {
    write(path, list)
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
                    slack_pins: vec![SlackPin::thread("T123", "C123", "1795712400.000001")],
                },
                SavedPane {
                    id: 2,
                    directory: None,
                    resume: None,
                    pull_requests: Vec::new(),
                    slack_pins: Vec::new(),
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
            slack_pins: Vec::new(),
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
