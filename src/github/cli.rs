use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, de::DeserializeOwned};

use super::PullRequest;

pub fn gh_executable() -> &'static str {
    // Apps launched from Finder may not have Homebrew on their PATH.
    ["/opt/homebrew/bin/gh", "/usr/local/bin/gh"]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .unwrap_or("gh")
}

#[derive(Deserialize)]
struct BranchPullRequest {
    title: String,
    url: String,
}

pub fn for_checkout(directory: &Path) -> Option<(PullRequest, String)> {
    let in_git = Command::new("/usr/bin/git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(directory)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !in_git.status.success() || in_git.stdout != b"true\n" {
        return None;
    }
    let result: BranchPullRequest =
        run_gh(&["pr", "view", "--json", "title,url"], Some(directory)).ok()?;
    let pr = PullRequest::in_text(&result.url).next()?;
    Some((pr, result.title))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Details {
    pub title: String,
    pub body: String,
    pub state: String,
    pub is_draft: bool,
    pub author: Option<Author>,
    pub base_ref_name: String,
    pub head_ref_name: String,
    pub updated_at: Option<String>,
    pub review_decision: Option<String>,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: usize,
    #[serde(default)]
    pub files: Vec<ChangedFile>,
}

impl Details {
    pub fn state_label(&self) -> &str {
        match (self.state.as_str(), self.is_draft) {
            ("OPEN", true) => "Draft",
            ("OPEN", false) => "Open",
            ("CLOSED", _) => "Closed",
            ("MERGED", _) => "Merged",
            (other, _) => other,
        }
    }

    pub fn review_label(&self) -> Option<&'static str> {
        match self.review_decision.as_deref() {
            Some("APPROVED") => Some("Approved"),
            Some("CHANGES_REQUESTED") => Some("Changes requested"),
            Some("REVIEW_REQUIRED") => Some("Review required"),
            _ => None,
        }
    }

    pub fn updated_date(&self) -> Option<&str> {
        self.updated_at.as_deref()?.split('T').next()
    }
}

#[derive(Deserialize)]
pub struct Author {
    pub login: String,
}

#[derive(Deserialize)]
pub struct ChangedFile {
    pub path: String,
}

pub fn details(pr: &PullRequest) -> Result<Details, String> {
    run_gh(
        &[
            "pr",
            "view",
            &pr.url(),
            "--json",
            "title,body,state,isDraft,author,baseRefName,headRefName,updatedAt,reviewDecision,additions,deletions,changedFiles,files",
        ],
        None,
    )
}

fn run_gh<T: DeserializeOwned>(args: &[&str], directory: Option<&Path>) -> Result<T, String> {
    let mut command = Command::new(gh_executable());
    command
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            "Install GitHub CLI (gh) and sign in with gh auth login.".to_owned()
        } else {
            format!("GitHub CLI could not start. {error}")
        }
    })?;

    fn read_pipe(mut pipe: impl Read) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).map(|_| bytes)
    }
    std::thread::scope(|scope| {
        // Drain both pipes while gh runs. PR bodies can exceed a pipe buffer.
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let stdout = scope.spawn(|| read_pipe(stdout));
        let stderr = scope.spawn(|| read_pipe(stderr));
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(match result {
                        Err(error) => format!("GitHub CLI stopped unexpectedly. {error}"),
                        _ => "GitHub took too long to respond.".to_owned(),
                    });
                }
            }
        };
        let read_error = || "Could not read the GitHub CLI response.".to_owned();
        if status.success() {
            let bytes = stdout
                .join()
                .map_err(|_| read_error())?
                .map_err(|_| read_error())?;
            serde_json::from_slice(&bytes)
                .map_err(|_| "GitHub returned an unreadable PR.".to_owned())
        } else {
            let bytes = stderr
                .join()
                .map_err(|_| read_error())?
                .map_err(|_| read_error())?;
            let message = String::from_utf8_lossy(&bytes);
            let message = message.trim();
            if message.is_empty() {
                Err("GitHub CLI could not load the pull request.".to_owned())
            } else {
                Err(message.to_owned())
            }
        }
    })
}
