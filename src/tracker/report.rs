//! A summary of one day's work, written by the on-device model: what the
//! day accomplished, the pull requests completed, and the most important
//! technical changes and changes for users.
//!
//! Pull requests come from GitHub: the user's own pull requests updated that
//! day, and any the day's records point to. The rest comes from the
//! tracker: messages sent to coding agents, recaps of terminals, and time
//! spent per task. When that is too long for the model in one go, each area
//! of work is condensed first and the summary is written from the notes.
//!
//! Reports are kept in `~/.camux/tracker/reports`, one file per day.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::clock;
use crate::github::{self, DayPullRequest, PullRequest};
use crate::inkling::{Inkling, Priority, Prompt};

/// Characters of activity notes the final request may carry. The model
/// reads 16k tokens in all, and the answer needs room too.
const ACTIVITY_BUDGET: usize = 20_000;
/// Characters of pull request descriptions and files in the final request.
const PULL_REQUEST_BUDGET: usize = 12_000;
/// Characters of one area's activity given to the model to condense.
const AREA_LIMIT: usize = 26_000;
/// Longest single message or recap kept, in characters.
const ENTRY_LIMIT: usize = 600;
/// Files listed per pull request.
const FILES_LISTED: usize = 12;
/// Impacts asked for in each list.
pub const IMPACTS: usize = 5;

/// What the tracker knows about a day, gathered by the panel.
pub struct Input {
    pub day: i64,
    pub active: u64,
    /// Time per task, then time elsewhere, as `(label, seconds)`.
    pub time: Vec<(String, u64)>,
    /// Activity by area of work.
    pub areas: Vec<Area>,
    /// Pull requests the day's records point to.
    pub linked: Vec<PullRequest>,
}

pub struct Area {
    pub label: String,
    /// Messages and recaps, oldest first, already formatted as lines.
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub generated_at: i64,
    pub overview: String,
    pub completed: Vec<PullRequestLine>,
    pub in_progress: Vec<PullRequestLine>,
    pub technical: Vec<Impact>,
    pub user: Vec<Impact>,
    /// What could not be looked at, such as GitHub being unreachable.
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PullRequestLine {
    pub url: String,
    pub repository: String,
    pub number: u64,
    pub title: String,
    pub additions: u64,
    pub deletions: u64,
    #[serde(default)]
    pub outcome: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Impact {
    pub title: String,
    pub detail: String,
    /// Urls of the related pull requests.
    #[serde(default)]
    pub pull_requests: Vec<String>,
}

/// A report being written.
pub struct Running {
    /// The step under way, for the panel.
    pub progress: Arc<Mutex<String>>,
    pub result: Receiver<Result<Report, String>>,
}

fn directory(tracker: &Path) -> PathBuf {
    tracker.join("reports")
}

fn file(tracker: &Path, day: i64) -> PathBuf {
    directory(tracker).join(format!("{}.json", clock::day_key(day)))
}

/// The report written earlier for `day`, if any.
pub fn load(tracker: &Path, day: i64) -> Option<Report> {
    let text = std::fs::read_to_string(file(tracker, day)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Bumped whenever a report is saved, so the panel can look again.
static SAVED: AtomicU64 = AtomicU64::new(0);
/// The past day being summarized in the background, if any.
static BACKFILLING: Mutex<Option<i64>> = Mutex::new(None);
/// How often the background pass looks for days left without a summary,
/// such as the day that just ended.
const BACKFILL_CHECK: Duration = Duration::from_secs(60 * 60);
/// How far back the background pass looks.
const BACKFILL_DAYS: i64 = 366;

pub fn saved_version() -> u64 {
    SAVED.load(Ordering::Acquire)
}

pub fn backfilling() -> Option<i64> {
    *BACKFILLING.lock().unwrap()
}

fn save(tracker: &Path, day: i64, report: &Report) -> Result<(), String> {
    std::fs::create_dir_all(directory(tracker)).map_err(|error| error.to_string())?;
    let text = serde_json::to_string_pretty(report).map_err(|error| error.to_string())?;
    std::fs::write(file(tracker, day), text).map_err(|error| error.to_string())?;
    SAVED.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

/// Summarizes, one at a time and newest first, every past day that has
/// recorded activity and no summary yet. Each step waits behind all other
/// work for the model, and holds back while background work is paused.
pub fn backfill(ctx: &egui::Context, inkling: Inkling, tracker: PathBuf) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        // Days that failed are left until camux next starts.
        let mut failed: HashSet<i64> = HashSet::new();
        loop {
            let today = clock::day_start(clock::now());
            let earliest = earliest_day(&tracker);
            let mut day = clock::shift_day(today, -1);
            for _ in 0..BACKFILL_DAYS {
                if earliest
                    .as_ref()
                    .is_none_or(|earliest| clock::day_key(day) < *earliest)
                {
                    break;
                }
                let due = !failed.contains(&day) && !file(&tracker, day).exists();
                if due && let Some(input) = super::panel::backfill_input(&tracker, day) {
                    *BACKFILLING.lock().unwrap() = Some(day);
                    ctx.request_repaint();
                    match write(&inkling, Priority::Backfill, &input, &|_| {}) {
                        Ok(report) => {
                            if save(&tracker, day, &report).is_err() {
                                failed.insert(day);
                            }
                        }
                        Err(_) => {
                            failed.insert(day);
                        }
                    }
                    *BACKFILLING.lock().unwrap() = None;
                    ctx.request_repaint();
                }
                day = clock::shift_day(day, -1);
            }
            std::thread::sleep(BACKFILL_CHECK);
        }
    });
}

/// `2026-11-26`, the first day the tracker has a file for.
fn earliest_day(tracker: &Path) -> Option<String> {
    std::fs::read_dir(tracker)
        .ok()?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let key = name.strip_suffix(".jsonl")?;
            (key.len() == 10 && key.as_bytes()[4] == b'-').then(|| key.to_owned())
        })
        .min()
}

/// Starts writing the report for `input.day` in the background.
pub fn start(ctx: &egui::Context, inkling: Inkling, tracker: PathBuf, input: Input) -> Running {
    let progress = Arc::new(Mutex::new("Starting…".to_owned()));
    let (send, result) = mpsc::channel();
    let step = Arc::clone(&progress);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let set = |text: String| {
            *step.lock().unwrap() = text;
            ctx.request_repaint();
        };
        let report = write(&inkling, Priority::Report, &input, &set);
        if let Ok(report) = &report {
            let _ = save(&tracker, input.day, report);
        }
        let _ = send.send(report);
        ctx.request_repaint();
    });
    Running { progress, result }
}

fn write(
    inkling: &Inkling,
    priority: Priority,
    input: &Input,
    set: &dyn Fn(String),
) -> Result<Report, String> {
    let mut notes = Vec::new();

    set("Looking up pull requests on GitHub…".to_owned());
    let start = input.day;
    let end = clock::shift_day(input.day, 1);
    let (viewer, pull_requests) = match github::day_pull_requests(
        &clock::iso_utc(start),
        &clock::iso_utc(end),
        &input.linked,
    ) {
        Ok(found) => (found.viewer, found.pull_requests),
        Err(error) => {
            notes.push(format!("GitHub was not available: {error}"));
            (String::new(), Vec::new())
        }
    };
    let merged_today = |pr: &DayPullRequest| {
        pr.merged_at
            .as_deref()
            .and_then(clock::parse_iso)
            .is_some_and(|at| at >= start && at < end)
    };
    let mine = |pr: &DayPullRequest| {
        pr.author
            .as_deref()
            .is_some_and(|author| author.eq_ignore_ascii_case(&viewer))
    };
    let completed: Vec<&DayPullRequest> = pull_requests
        .iter()
        .filter(|pr| mine(pr) && merged_today(pr))
        .collect();
    let in_progress: Vec<&DayPullRequest> = pull_requests
        .iter()
        .filter(|pr| mine(pr) && pr.state == "OPEN")
        .collect();
    let others: Vec<&DayPullRequest> = pull_requests.iter().filter(|pr| !mine(pr)).collect();

    let activity = activity_notes(inkling, priority, input, set)?;
    if completed.is_empty() && in_progress.is_empty() && activity.trim().is_empty() {
        return Err("Nothing was recorded for this day.".to_owned());
    }

    let mut text = format!("Day: {}\n", clock::day_title(input.day));
    text.push_str(&format!("Active time: {}\n", clock::duration(input.active)));
    if !input.time.is_empty() {
        text.push_str("Time spent: ");
        let spent: Vec<String> = input
            .time
            .iter()
            .take(12)
            .map(|(label, seconds)| format!("{label} {}", clock::duration(*seconds)))
            .collect();
        text.push_str(&spent.join("; "));
        text.push('\n');
    }
    let listed = completed.len() + in_progress.len() + others.len().min(8);
    let per_pull_request = PULL_REQUEST_BUDGET / listed.max(1);
    text.push_str("\n# Pull requests merged this day\n");
    if completed.is_empty() {
        text.push_str("(none)\n");
    }
    for pr in &completed {
        describe(&mut text, pr, per_pull_request);
    }
    text.push_str("\n# Pull requests in progress\n");
    if in_progress.is_empty() {
        text.push_str("(none)\n");
    }
    for pr in &in_progress {
        describe(&mut text, pr, per_pull_request);
    }
    if !others.is_empty() {
        text.push_str("\n# Other people's pull requests the work referred to\n");
        for pr in others.iter().take(8) {
            describe(&mut text, pr, per_pull_request);
        }
    }
    text.push_str("\n# Work by area\n");
    text.push_str(&activity);

    set("Writing the summary…".to_owned());
    let impact = json!({
        "type": "array", "maxItems": IMPACTS, "items": {
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "detail": {"type": "string"},
                "refs": {"type": "array", "items": {"type": "string"}},
            },
            "required": ["title", "detail", "refs"],
            "additionalProperties": false,
        }
    });
    let answer = ask(
        inkling,
        priority,
        "Day summary",
        Prompt::TrackerReport,
        text,
        json!({
            "overview": {"type": "string"},
            "completed": {"type": "array", "items": {
                "type": "object",
                "properties": {"ref": {"type": "string"}, "outcome": {"type": "string"}},
                "required": ["ref", "outcome"],
                "additionalProperties": false,
            }},
            "technical_impacts": impact.clone(),
            "user_impacts": impact,
        }),
        2000,
    )?;

    let line = |pr: &DayPullRequest| PullRequestLine {
        url: pr.url.clone(),
        repository: pr.repository.clone(),
        number: pr.number,
        title: pr.title.clone(),
        additions: pr.additions,
        deletions: pr.deletions,
        outcome: String::new(),
    };
    let mut completed: Vec<PullRequestLine> = completed.into_iter().map(line).collect();
    let in_progress: Vec<PullRequestLine> = in_progress.into_iter().map(line).collect();
    let known: Vec<PullRequestLine> = completed
        .iter()
        .chain(&in_progress)
        .cloned()
        .chain(others.into_iter().map(line))
        .collect();
    for entry in answer["completed"].as_array().into_iter().flatten() {
        let reference = entry["ref"].as_str().unwrap_or_default();
        if let Some(index) = find(&completed, reference) {
            completed[index].outcome = tidy(entry["outcome"].as_str().unwrap_or_default());
        }
    }
    let impacts = |key: &str| -> Vec<Impact> {
        answer[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let title = tidy(item["title"].as_str()?);
                if title.is_empty() {
                    return None;
                }
                let mut pull_requests: Vec<String> = item["refs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter_map(|reference| find(&known, reference))
                    .map(|index| known[index].url.clone())
                    .collect();
                pull_requests.dedup();
                Some(Impact {
                    title,
                    detail: tidy(item["detail"].as_str().unwrap_or_default()),
                    pull_requests,
                })
            })
            .take(IMPACTS)
            .collect()
    };
    Ok(Report {
        generated_at: clock::now(),
        overview: answer["overview"]
            .as_str()
            .map(str::trim)
            .unwrap_or_default()
            .to_owned(),
        technical: impacts("technical_impacts"),
        user: impacts("user_impacts"),
        completed,
        in_progress,
        notes,
    })
}

/// The day's activity as notes by area: as recorded when it fits, otherwise
/// each area condensed by the model.
fn activity_notes(
    inkling: &Inkling,
    priority: Priority,
    input: &Input,
    set: &dyn Fn(String),
) -> Result<String, String> {
    let areas: Vec<(&str, String)> = input
        .areas
        .iter()
        .filter(|area| !area.lines.is_empty())
        .map(|area| (area.label.as_str(), area_text(area, AREA_LIMIT)))
        .collect();
    let whole: usize = areas
        .iter()
        .map(|(label, text)| label.len() + text.len() + 8)
        .sum();
    if whole <= ACTIVITY_BUDGET {
        return Ok(areas
            .iter()
            .map(|(label, text)| format!("## {label}\n{text}\n"))
            .collect());
    }
    // Small areas are kept as they are; the rest are condensed, largest
    // first, until everything fits.
    let mut order: Vec<usize> = (0..areas.len()).collect();
    order.sort_by_key(|&index| std::cmp::Reverse(areas[index].1.len()));
    let mut texts: Vec<String> = areas.iter().map(|(_, text)| text.clone()).collect();
    let mut total = whole;
    let mut condense = Vec::new();
    for &index in &order {
        if total <= ACTIVITY_BUDGET {
            break;
        }
        condense.push(index);
        // A condensed area takes about this much.
        total = total - texts[index].len() + 700;
    }
    for (step, &index) in condense.iter().enumerate() {
        let (label, text) = &areas[index];
        set(format!(
            "Condensing the day's activity ({} of {})…",
            step + 1,
            condense.len()
        ));
        let answer = ask(
            inkling,
            priority,
            &format!("Day summary: condense {label}"),
            Prompt::TrackerCondense,
            format!("Area: {label}\n\n{text}"),
            json!({"summary": {"type": "string"}}),
            400,
        )?;
        texts[index] = answer["summary"].as_str().map(tidy).unwrap_or_default();
    }
    let mut notes = String::new();
    for (index, (label, _)) in areas.iter().enumerate() {
        if texts[index].is_empty() {
            continue;
        }
        notes.push_str(&format!("## {label}\n{}\n\n", texts[index]));
        if notes.len() > ACTIVITY_BUDGET {
            // Still too long after condensing: the smallest areas go.
            break;
        }
    }
    Ok(notes)
}

/// An area's lines, each shortened, newest kept when there are too many.
fn area_text(area: &Area, limit: usize) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut length = 0;
    for line in area.lines.iter().rev() {
        let line = shorten(
            &line.split_whitespace().collect::<Vec<_>>().join(" "),
            ENTRY_LIMIT,
        );
        length += line.len() + 1;
        if length > limit {
            break;
        }
        kept.push(line);
    }
    kept.reverse();
    kept.join("\n")
}

fn describe(text: &mut String, pr: &DayPullRequest, budget: usize) {
    text.push_str(&format!(
        "[{}#{}] {} (+{} −{}, {} files)\n",
        pr.repository, pr.number, pr.title, pr.additions, pr.deletions, pr.changed_files
    ));
    let mut files: Vec<_> = pr.files.iter().collect();
    files.sort_by_key(|file| std::cmp::Reverse(file.additions + file.deletions));
    if !files.is_empty() {
        let paths: Vec<&str> = files
            .iter()
            .take(FILES_LISTED)
            .map(|file| file.path.as_str())
            .collect();
        text.push_str(&format!("Files: {}\n", paths.join(", ")));
    }
    let body = plain_description(&pr.body);
    let room = budget.saturating_sub(200).max(200);
    if !body.is_empty() {
        text.push_str(&format!("Description: {}\n", shorten(&body, room)));
    }
}

/// A description without HTML comments (template instructions) or images,
/// on one line.
fn plain_description(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        rest = match rest[start..].find("-->") {
            Some(end) => &rest[start + end + 3..],
            None => "",
        };
    }
    out.push_str(rest);
    out.split_whitespace()
        .filter(|word| !word.starts_with("![") && !word.starts_with("<img"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shorten(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// The line `reference` (`owner/repo#12`, `repo#12` or `#12`) points to.
fn find(lines: &[PullRequestLine], reference: &str) -> Option<usize> {
    let reference = reference
        .trim()
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    let (repository, number) = reference.rsplit_once('#')?;
    let number: u64 = number.trim().parse().ok()?;
    let matches: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            let full = line.repository.to_ascii_lowercase();
            line.number == number
                && (repository.is_empty()
                    || full == repository
                    || full.rsplit('/').next() == Some(repository))
        })
        .map(|(index, _)| index)
        .collect();
    match matches.as_slice() {
        [only] => Some(*only),
        _ => None,
    }
}

fn ask(
    inkling: &Inkling,
    priority: Priority,
    label: &str,
    prompt: Prompt,
    text: String,
    properties: Value,
    max_tokens: u32,
) -> Result<Value, String> {
    let answer = inkling
        .complete_json(
            priority,
            label.to_owned(),
            prompt,
            text,
            properties,
            max_tokens,
        )
        .recv()
        .map_err(|_| "The model stopped unexpectedly.".to_owned())??;
    serde_json::from_str(&answer)
        .map_err(|error| format!("Unreadable answer from the model: {error}"))
}

fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
