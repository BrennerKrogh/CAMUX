//! Works out what is running in a pane and how to bring it back later.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// A program that can pick up where it left off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resume {
    /// A Claude Code conversation.
    Claude { session: String },
    /// A Codex conversation. Without an id, Codex shows its own list of
    /// conversations to choose from.
    Codex { session: Option<String> },
}

impl Resume {
    /// The command line that resumes the conversation.
    pub fn command(&self) -> String {
        match self {
            Self::Claude { session } => format!("claude --resume {session}"),
            Self::Codex {
                session: Some(session),
            } => format!("codex resume {session}"),
            Self::Codex { session: None } => "codex resume".to_owned(),
        }
    }

    /// Whether every id is a plain identifier. Ids are typed into a shell on
    /// restore, so anything else is refused.
    pub fn is_safe(&self) -> bool {
        match self {
            Self::Claude { session } => is_uuid(session),
            Self::Codex { session } => session.as_deref().is_none_or(is_uuid),
        }
    }
}

/// What the process in the foreground of a pane is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Foreground {
    /// The program's name, as it was invoked: `claude`, `codex`, `zsh`.
    pub program: Option<String>,
    /// The directory a restored pane should start in.
    pub directory: Option<PathBuf>,
    pub resume: Option<Resume>,
}

impl Foreground {
    /// A short label for a pane header: the program and the folder it is
    /// working in, such as `codex · ~` or `claude · CAMUX`.
    pub fn label(&self) -> Option<String> {
        let folder = self.directory.as_deref().map(|directory| {
            if Some(directory) == std::env::home_dir().as_deref() {
                "~".to_owned()
            } else {
                directory.file_name().map_or_else(
                    || "/".to_owned(),
                    |name| name.to_string_lossy().into_owned(),
                )
            }
        });
        match (&self.program, folder) {
            (Some(program), Some(folder)) => Some(format!("{program} · {folder}")),
            (Some(program), None) => Some(program.clone()),
            (None, folder) => folder,
        }
    }
}

/// Inspects process `pid`. `claude_sessions` is the directory where Claude
/// Code records its running sessions, one file per process.
pub fn inspect(pid: u32, claude_sessions: &Path) -> Option<Foreground> {
    let mut system = System::new().ok()?;
    let pid = Pid::from_u32(pid);
    let wanted = ProcessRefreshKind::nothing()
        .with_cmd(UpdateKind::Always)
        .with_cwd(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, wanted);
    let process = system.process(pid)?;

    let arguments: Vec<String> = process
        .cmd()
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let record = claude_record(&claude_sessions.join(format!("{}.json", pid.as_u32())), pid);
    let resume = resume_for(
        &arguments,
        record.as_ref().map(|record| record.session.as_str()),
    );

    // Claude Code's own record of its project directory is what `--resume`
    // needs; otherwise use where the process is now.
    let directory = match (&resume, record) {
        (Some(Resume::Claude { .. }), Some(record)) => record.directory,
        _ => None,
    }
    .or_else(|| process.cwd().map(Path::to_path_buf));

    // A login shell is invoked as `-zsh`.
    let program = arguments
        .first()
        .and_then(|program| program.rsplit('/').next())
        .map(|program| program.trim_start_matches('-').to_owned())
        .filter(|program| !program.is_empty());

    Some(Foreground {
        program,
        directory,
        resume,
    })
}

pub fn directory(pid: u32) -> Option<PathBuf> {
    let mut system = System::new().ok()?;
    let pid = Pid::from_u32(pid);
    let wanted = ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, wanted);
    system.process(pid)?.cwd().map(Path::to_path_buf)
}

/// How to resume the program started with `arguments`, if it is one that can
/// be resumed. `claude_session` is the conversation id Claude Code recorded
/// for the process, if any.
fn resume_for(arguments: &[String], claude_session: Option<&str>) -> Option<Resume> {
    let program = arguments.first()?.rsplit('/').next()?;
    let rest = &arguments[1..];
    let has = |flag: &str| rest.iter().any(|argument| argument == flag);
    let value_after = |flags: &[&str]| {
        rest.windows(2)
            .find(|pair| flags.contains(&pair[0].as_str()))
            .map(|pair| pair[1].as_str())
    };

    match program {
        "claude" => {
            // One-shot runs have no conversation to return to.
            if has("-p") || has("--print") {
                return None;
            }
            let session = claude_session
                .or_else(|| value_after(&["--resume", "-r", "--session-id"]))
                .filter(|session| is_uuid(session))?;
            Some(Resume::Claude {
                session: session.to_owned(),
            })
        }
        "codex" => match rest.first().map(String::as_str) {
            None => Some(Resume::Codex { session: None }),
            Some("resume") => Some(Resume::Codex {
                session: rest.get(1).filter(|session| is_uuid(session)).cloned(),
            }),
            // Other subcommands (`exec`, `login`, ...) are not conversations.
            Some(_) => None,
        },
        _ => None,
    }
}

struct ClaudeRecord {
    session: String,
    directory: Option<PathBuf>,
}

/// Reads Claude Code's record for a running process. The file format belongs
/// to Claude Code and may change; anything unexpected yields `None`.
fn claude_record(path: &Path, pid: Pid) -> Option<ClaudeRecord> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Record {
        pid: u32,
        session_id: String,
        cwd: Option<PathBuf>,
    }

    let record: Record = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    // A stale file from an earlier process that had the same id.
    if record.pid != pid.as_u32() || !is_uuid(&record.session_id) {
        return None;
    }
    Some(ClaudeRecord {
        session: record.session_id,
        directory: record.cwd,
    })
}

/// Whether `text` has the shape `8-4-4-4-12` in hexadecimal.
fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.chars().all(|c| c.is_ascii_hexdigit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "cccde66a-bf9f-455f-a70e-2c2f82a3dd3c";
    const OTHER: &str = "98c50671-182f-4367-988d-6d8f26e70d1f";

    fn arguments(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    fn claude(session: &str) -> Option<Resume> {
        Some(Resume::Claude {
            session: session.to_owned(),
        })
    }

    #[test]
    fn claude_uses_the_recorded_conversation() {
        assert_eq!(resume_for(&arguments("claude"), Some(ID)), claude(ID));
        // The record is current; an id on the command line may be older.
        assert_eq!(
            resume_for(&arguments(&format!("claude --resume {OTHER}")), Some(ID)),
            claude(ID)
        );
    }

    #[test]
    fn claude_falls_back_to_its_command_line() {
        assert_eq!(
            resume_for(&arguments(&format!("claude --resume {ID}")), None),
            claude(ID)
        );
        assert_eq!(
            resume_for(&arguments(&format!("/usr/local/bin/claude -r {ID}")), None),
            claude(ID)
        );
    }

    #[test]
    fn claude_without_a_known_conversation_is_not_resumed() {
        assert_eq!(resume_for(&arguments("claude"), None), None);
        assert_eq!(resume_for(&arguments("claude --resume"), None), None);
    }

    #[test]
    fn one_shot_claude_runs_are_not_resumed() {
        assert_eq!(
            resume_for(&arguments("claude -p summarize"), Some(ID)),
            None
        );
    }

    #[test]
    fn codex_resumes_by_id_or_shows_its_list() {
        assert_eq!(
            resume_for(&arguments("/opt/bin/codex"), None),
            Some(Resume::Codex { session: None })
        );
        assert_eq!(
            resume_for(&arguments(&format!("codex resume {ID}")), None),
            Some(Resume::Codex {
                session: Some(ID.to_owned())
            })
        );
        assert_eq!(
            resume_for(&arguments("codex resume --last"), None),
            Some(Resume::Codex { session: None })
        );
        assert_eq!(resume_for(&arguments("codex exec build"), None), None);
    }

    #[test]
    fn other_programs_are_not_resumed() {
        assert_eq!(resume_for(&arguments("-zsh"), None), None);
        assert_eq!(resume_for(&arguments("vim notes.txt"), Some(ID)), None);
        assert_eq!(resume_for(&[], None), None);
    }

    #[test]
    fn commands_are_built_from_validated_ids() {
        assert_eq!(
            claude(ID).unwrap().command(),
            format!("claude --resume {ID}")
        );
        assert_eq!(Resume::Codex { session: None }.command(), "codex resume");
        assert!(claude(ID).unwrap().is_safe());
        let hostile = Resume::Claude {
            session: "x; rm -rf ~".to_owned(),
        };
        assert!(!hostile.is_safe());
        assert!(!is_uuid("cccde66a-bf9f-455f-a70e-2c2f82a3dd3"));
        assert!(!is_uuid(""));
    }

    #[test]
    fn reads_claude_code_session_records() {
        let directory = std::env::temp_dir().join(format!("camux-claude-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("4242.json");
        std::fs::write(
            &path,
            format!(r#"{{"pid":4242,"sessionId":"{ID}","cwd":"/work/project","status":"idle"}}"#),
        )
        .unwrap();

        let record = claude_record(&path, Pid::from_u32(4242)).expect("record is read");
        assert_eq!(record.session, ID);
        assert_eq!(record.directory, Some(PathBuf::from("/work/project")));
        // The same file does not describe a different process.
        assert!(claude_record(&path, Pid::from_u32(4243)).is_none());
        assert!(claude_record(&directory.join("missing.json"), Pid::from_u32(1)).is_none());

        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// Prints what would be saved for real processes:
    /// `CAMUX_INSPECT_PIDS=123,456 cargo test print_inspection -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_inspection() {
        let sessions = std::env::home_dir().unwrap().join(".claude/sessions");
        for pid in std::env::var("CAMUX_INSPECT_PIDS")
            .unwrap_or_default()
            .split(',')
        {
            let Ok(pid) = pid.trim().parse() else {
                continue;
            };
            let found = inspect(pid, &sessions);
            let command = found
                .as_ref()
                .and_then(|found| found.resume.as_ref())
                .map(Resume::command);
            let label = found.as_ref().and_then(Foreground::label);
            println!("{pid}: label {label:?} | {command:?}");
        }
    }

    #[test]
    fn inspects_a_running_process() {
        let nowhere = Path::new("/nonexistent");
        let foreground = inspect(std::process::id(), nowhere).expect("this process exists");
        assert_eq!(foreground.directory, std::env::current_dir().ok());
        assert_eq!(foreground.resume, None);
    }
}
