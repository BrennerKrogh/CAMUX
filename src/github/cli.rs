use std::collections::HashSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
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
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub review_decision: Option<String>,
    pub total_comments_count: Option<u64>,
    pub checks: Option<Checks>,
    pub stack: Option<Stack>,
    #[serde(default)]
    pub assignees: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: usize,
    #[serde(default)]
    pub files: Vec<ChangedFile>,
    /// `body` prepared for the Markdown viewer; filled in after loading.
    #[serde(skip)]
    pub body_markdown: String,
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
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    /// ADDED, DELETED, MODIFIED, RENAMED, COPIED or CHANGED.
    #[serde(default)]
    pub change_type: String,
}

/// One file's changes as GitHub shows them: a unified diff without the
/// file header lines. GitHub leaves `patch` out for binary files and for
/// diffs too large to show.
#[derive(Deserialize)]
pub struct FilePatch {
    pub filename: String,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub previous_filename: Option<String>,
    pub patch: Option<String>,
}

/// Every changed file of `pr` with its diff, in GitHub's order.
pub fn patches(pr: &PullRequest) -> Result<Vec<FilePatch>, String> {
    let endpoint = format!(
        "repos/{}/pulls/{}/files?per_page=100",
        pr.repository(),
        pr.number
    );
    let pages: Vec<Vec<FilePatch>> = run_gh(
        &[
            "api",
            &endpoint,
            "--hostname",
            "github.com",
            "--paginate",
            "--slurp",
        ],
        None,
    )?;
    Ok(pages.into_iter().flatten().collect())
}

/// Everything people wrote on a pull request: conversation comments,
/// reviews, and the review threads attached to lines of code.
#[derive(Deserialize)]
pub struct Conversation {
    pub comments: Vec<Comment>,
    pub reviews: Vec<Review>,
    pub threads: Vec<Thread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub author: Option<Author>,
    pub body: String,
    pub created_at: String,
    pub url: String,
    /// For review comments: the diff lines the comment was made on.
    #[serde(default)]
    pub diff_hunk: Option<String>,
    /// `body` prepared for the Markdown viewer; filled in after loading.
    #[serde(skip)]
    pub markdown: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub author: Option<Author>,
    pub body: String,
    /// APPROVED, CHANGES_REQUESTED, COMMENTED, DISMISSED or PENDING.
    pub state: String,
    pub submitted_at: Option<String>,
    pub url: String,
    #[serde(skip)]
    pub markdown: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub path: String,
    /// Line in the current diff; `None` once the code has changed.
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    /// RIGHT: the new version of the file; LEFT: the old one.
    pub diff_side: String,
    pub comments: Vec<Comment>,
}

pub fn conversation(pr: &PullRequest) -> Result<Conversation, String> {
    const QUERY: &str = r#"
        query($owner: String!, $name: String!, $number: Int!) {
          repository(owner: $owner, name: $name) {
            pullRequest(number: $number) {
              comments(first: 100) {
                nodes { author { login } body createdAt url }
              }
              reviews(first: 100) {
                nodes { author { login } body state submittedAt url }
              }
              reviewThreads(first: 100) {
                nodes {
                  isResolved isOutdated path line originalLine diffSide
                  comments(first: 100) {
                    nodes { author { login } body createdAt url diffHunk }
                  }
                }
              }
            }
          }
        }
    "#;
    const SELECT: &str = r#"
        .data.repository.pullRequest
        | {
            comments: [.comments.nodes[]? | select(. != null)],
            reviews: [.reviews.nodes[]? | select(. != null)],
            threads: [.reviewThreads.nodes[]? | select(. != null)
              | .comments = [.comments.nodes[]? | select(. != null)]]
          }
    "#;
    let repo = pr.repository();
    let (owner, name) = repo
        .split_once('/')
        .expect("owner and repository are separated by a slash");
    run_gh(
        &[
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            &format!("query={QUERY}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
            "-F",
            &format!("number={}", pr.number),
            "--jq",
            SELECT,
        ],
        None,
    )
}

#[derive(Deserialize)]
pub struct Checks {
    pub state: String,
    pub count: u64,
}

#[derive(Deserialize)]
pub struct Stack {
    pub position: u64,
    pub size: u64,
}

impl Checks {
    pub fn label(&self) -> Option<String> {
        let state = match self.state.as_str() {
            "SUCCESS" => "Checks passed",
            "FAILURE" | "ERROR" => "Checks failed",
            "EXPECTED" | "PENDING" => "Checks pending",
            _ => return None,
        };
        (self.count > 0).then(|| format!("{state} ({})", self.count))
    }
}

pub fn details(pr: &PullRequest) -> Result<Details, String> {
    const QUERY: &str = r#"
        query($owner: String!, $name: String!, $number: Int!) {
          repository(owner: $owner, name: $name) {
            pullRequest(number: $number) {
              title body state isDraft author { login }
              baseRefName headRefName createdAt updatedAt reviewDecision totalCommentsCount
              additions deletions changedFiles
              files(first: 100) { nodes { path additions deletions changeType } }
              assignees(first: 100) { nodes { login } }
              labels(first: 100) { nodes { name } }
              stack { size }
              stackEntry { position }
              commits(last: 1) {
                nodes { commit { statusCheckRollup { state contexts(first: 1) { totalCount } } } }
              }
            }
          }
        }
    "#;
    const SELECT: &str = r#"
        .data.repository.pullRequest
        | .files = [.files.nodes[]? | select(. != null)]
        | .assignees = [.assignees.nodes[]? | .login // empty]
        | .labels = [.labels.nodes[]? | .name // empty]
        | .checks = (.commits.nodes[0].commit.statusCheckRollup
            | if . == null then null else {state, count: .contexts.totalCount} end)
        | .stack = (if .stackEntry == null or .stack == null then null
            else {position: .stackEntry.position, size: .stack.size} end)
    "#;
    let repo = pr.repository();
    let (owner, name) = repo
        .split_once('/')
        .expect("owner and repository are separated by a slash");
    run_gh(
        &[
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            &format!("query={QUERY}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
            "-F",
            &format!("number={}", pr.number),
            "--jq",
            SELECT,
        ],
        None,
    )
}

#[derive(Deserialize)]
struct Notification {
    unread: bool,
    subject: NotificationSubject,
}

#[derive(Deserialize)]
struct NotificationSubject {
    #[serde(rename = "type")]
    kind: String,
    url: Option<String>,
}

pub fn unread_pull_requests(repo: &str) -> Result<HashSet<u64>, String> {
    let endpoint = format!("repos/{repo}/notifications?all=false&per_page=50");
    let pages: Vec<Vec<Notification>> = run_gh(
        &[
            "api",
            &endpoint,
            "--hostname",
            "github.com",
            "--paginate",
            "--slurp",
        ],
        None,
    )?;
    let prefix = format!("https://api.github.com/repos/{repo}/pulls/");
    Ok(pages
        .into_iter()
        .flatten()
        .filter(|notification| notification.unread && notification.subject.kind == "PullRequest")
        .filter_map(|notification| {
            let url = notification.subject.url?.to_ascii_lowercase();
            url.strip_prefix(&prefix)?.parse().ok()
        })
        .collect())
}

pub fn checkout_repository(directory: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["remote", "-v"])
        .current_dir(directory)
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    text.lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            let remote = columns.next()?;
            let url = columns.next()?;
            let path = [
                "https://github.com/",
                "ssh://git@github.com/",
                "git@github.com:",
            ]
            .into_iter()
            .find_map(|prefix| url.strip_prefix(prefix))?;
            let path = path.trim_end_matches('/').trim_end_matches(".git");
            let identity = format!("https://github.com/{path}/pull/1");
            let repository = PullRequest::in_text(&identity).next()?.repository();
            Some((remote != "origin", repository))
        })
        .min()
        .map(|(_, repository)| repository)
}

pub fn open_pull_requests(repo: &str) -> Result<Vec<(PullRequest, String)>, String> {
    let endpoint = format!("repos/{repo}/pulls?state=open&per_page=100");
    #[derive(Deserialize)]
    struct ListedPullRequest {
        html_url: String,
        title: String,
    }
    let pages: Vec<Vec<ListedPullRequest>> = run_gh(
        &[
            "api",
            &endpoint,
            "--hostname",
            "github.com",
            "--paginate",
            "--slurp",
        ],
        None,
    )?;
    Ok(pages
        .into_iter()
        .flatten()
        .filter_map(|row| Some((PullRequest::in_text(&row.html_url).next()?, row.title)))
        .collect())
}

/// Pull requests to fetch per page of a repository's list.
pub const PAGE_SIZE: usize = 100;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedPullRequest {
    pub url: String,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub is_draft: bool,
    pub author: Option<Author>,
    pub updated_at: Option<String>,
}

impl ListedPullRequest {
    pub fn state_label(&self) -> &str {
        match (self.state.as_str(), self.is_draft) {
            ("OPEN", true) => "Draft",
            ("OPEN", false) => "Open",
            ("CLOSED", _) => "Closed",
            ("MERGED", _) => "Merged",
            (other, _) => other,
        }
    }
}

#[derive(Deserialize)]
pub struct PullRequestPage {
    pub total: u64,
    /// Cursor for the next page; `None` on the last one.
    pub next: Option<String>,
    pub items: Vec<ListedPullRequest>,
}

/// One page of `repo`'s pull requests, most recently updated first.
pub fn repository_pull_requests(
    repo: &str,
    open_only: bool,
    after: Option<&str>,
) -> Result<PullRequestPage, String> {
    let states = if open_only { ", states: [OPEN]" } else { "" };
    let query = format!(
        r#"
        query($owner: String!, $name: String!, $after: String) {{
          repository(owner: $owner, name: $name) {{
            pullRequests(first: {PAGE_SIZE}, after: $after{states},
                         orderBy: {{ field: UPDATED_AT, direction: DESC }}) {{
              totalCount
              pageInfo {{ hasNextPage endCursor }}
              nodes {{ url title state isDraft author {{ login }} updatedAt }}
            }}
          }}
        }}
    "#
    );
    const SELECT: &str = r#"
        .data.repository.pullRequests
        | {total: .totalCount,
           next: (if .pageInfo.hasNextPage then .pageInfo.endCursor else null end),
           items: [.nodes[]? | select(. != null)]}
    "#;
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| format!("{repo} is not an owner/name repository"))?;
    let owner = format!("owner={owner}");
    let name = format!("name={name}");
    let query = format!("query={query}");
    let after = after.map(|cursor| format!("after={cursor}"));
    let mut args = vec![
        "api",
        "graphql",
        "--hostname",
        "github.com",
        "-f",
        &query,
        "-f",
        &owner,
        "-f",
        &name,
    ];
    if let Some(after) = &after {
        args.extend(["-f", after]);
    }
    args.extend(["--jq", SELECT]);
    run_gh(&args, None)
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayFile {
    pub path: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
}

/// A pull request as the day summary needs it.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayPullRequest {
    pub url: String,
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// OPEN, CLOSED or MERGED.
    pub state: String,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    /// `owner/name`.
    pub repository: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub changed_files: u64,
    #[serde(default)]
    pub files: Vec<DayFile>,
}

#[derive(Deserialize)]
pub struct DayPullRequests {
    /// The signed-in user.
    pub viewer: String,
    pub pull_requests: Vec<DayPullRequest>,
}

/// The signed-in user's pull requests updated between `from` and `to` (UTC
/// timestamps like `2026-11-28T08:00:00Z`), and the pull requests in
/// `also`, without repeats.
pub fn day_pull_requests(
    from: &str,
    to: &str,
    also: &[PullRequest],
) -> Result<DayPullRequests, String> {
    const FIELDS: &str = "url number title body state mergedAt author { login } \
        repository { nameWithOwner } additions deletions changedFiles \
        files(first: 60) { nodes { path additions deletions } }";
    let mut query = format!(
        "query($q: String!) {{ viewer {{ login }} \
         search(query: $q, type: ISSUE, first: 100) {{ nodes {{ ... on PullRequest {{ {FIELDS} }} }} }}"
    );
    // Owner and name come from `PullRequest`, which only accepts plain names.
    for (index, pr) in also.iter().take(40).enumerate() {
        let repo = pr.repository();
        let Some((owner, name)) = repo.split_once('/') else {
            continue;
        };
        query.push_str(&format!(
            " p{index}: repository(owner: \"{owner}\", name: \"{name}\") \
             {{ pullRequest(number: {}) {{ {FIELDS} }} }}",
            pr.number
        ));
    }
    query.push_str(" }");
    const SELECT: &str = r#"
        def tidy: select(. != null and .url != null)
            | .repository = .repository.nameWithOwner
            | .author = .author.login
            | .files = [.files.nodes[]? | select(. != null)];
        .data as $data
        | {viewer: $data.viewer.login,
           pull_requests: ([$data.search.nodes[]? | tidy]
             + [$data | to_entries[] | select(.key | startswith("p")) | .value.pullRequest | tidy]
             | unique_by(.url))}
    "#;
    let search = format!("q=is:pr author:@me updated:{from}..{to}");
    let query = format!("query={query}");
    run_gh(
        &[
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            &query,
            "-f",
            &search,
            "--jq",
            SELECT,
        ],
        None,
    )
}

pub fn changed_paths(pr: &PullRequest) -> Result<Vec<PathBuf>, String> {
    let endpoint = format!(
        "repos/{}/pulls/{}/files?per_page=100",
        pr.repository(),
        pr.number
    );
    #[derive(Deserialize)]
    struct ChangedPath {
        filename: PathBuf,
        previous_filename: Option<PathBuf>,
    }
    let pages: Vec<Vec<ChangedPath>> = run_gh(
        &[
            "api",
            &endpoint,
            "--hostname",
            "github.com",
            "--paginate",
            "--slurp",
        ],
        None,
    )?;
    Ok(pages
        .into_iter()
        .flatten()
        .flat_map(|item| std::iter::once(item.filename).chain(item.previous_filename))
        .filter(|path| {
            path.components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        })
        .collect())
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
