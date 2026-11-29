//! Suggested next messages for a coding agent session.
//!
//! The local model reads the session's own conversation, the end of its
//! screen, and how the user answered similar agent messages before in the
//! same project, and proposes one to three things to send next. They show above
//! the session and Cmd+W, Cmd+E and Cmd+R send them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::work::Transcript;
use crate::inkling::{Inkling, Priority, Prompt};

/// At most this many suggestions per session.
pub const MAX: usize = 3;
/// How often a project's earlier conversations are read again.
const REFRESH: Duration = Duration::from_secs(10 * 60);
/// Longer messages are one-offs, not something to suggest.
const LONGEST: usize = 160;
/// Commands one keystroke must never send: they end, empty or rewind the
/// conversation, or switch account.
const NEVER: [&str; 7] = [
    "/exit", "/quit", "/clear", "/rewind", "/resume", "/login", "/logout",
];

/// A session's suggestions and the request for new ones.
#[derive(Default)]
pub(super) struct Suggestions {
    pub list: Vec<String>,
    pub pending: Option<Receiver<Result<String, String>>>,
}

impl Suggestions {
    /// Collects an answer if one has arrived. Returns true when the list
    /// changed.
    pub fn poll(&mut self) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        let answer = match pending.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(String::new()),
        };
        self.pending = None;
        let Ok(json) = answer else {
            return false;
        };
        let Ok(value) = serde_json::from_str::<Value>(&json) else {
            return false;
        };
        let list: Vec<String> = value["suggestions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|text| text.trim().trim_matches('"').trim().to_owned())
            .filter(|text| {
                !text.is_empty() && text.chars().count() <= LONGEST && !is_forbidden(text)
            })
            .fold(Vec::new(), |mut list, text| {
                if !list
                    .iter()
                    .any(|seen: &String| seen.eq_ignore_ascii_case(&text))
                {
                    list.push(text);
                }
                list
            });
        // A new list replaces the old one; an unusable answer keeps it.
        if list.is_empty() {
            return false;
        }
        self.list = list;
        self.list.truncate(MAX);
        true
    }

    /// Asks the model for suggestions for an agent session showing
    /// `screen`. The conversation and the user's past replies are read on a
    /// thread of their own, since the files can be large.
    pub fn request(&mut self, inkling: &Inkling, screen: &str, agent: &Agent) {
        let (reply, answer) = std::sync::mpsc::channel();
        let inkling = inkling.clone();
        let screen = screen.to_owned();
        let agent = agent.clone();
        std::thread::spawn(move || {
            let text = prompt(&screen, &agent);
            // Naming the situation first keeps a small model's suggestions
            // on what the conversation shows. The key sorts before
            // "suggestions".
            let properties = json!({
                "situation": {
                    "type": "string",
                    "enum": ["question", "finished", "working"],
                },
                "suggestions": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": MAX,
                }
            });
            let answer = inkling.complete_json(
                Priority::Summary,
                "Next-message suggestions".to_owned(),
                Prompt::Suggestions,
                text,
                properties,
                200,
            );
            let _ = reply.send(answer.recv().unwrap_or_else(|_| Err(String::new())));
        });
        self.pending = Some(answer);
    }
}

fn is_forbidden(text: &str) -> bool {
    let command = text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase();
    NEVER.contains(&command.as_str())
}

/// A pane running a coding agent.
#[derive(Clone, Debug)]
pub struct Agent {
    /// The folder it runs in.
    pub root: PathBuf,
    /// Its conversation, if found.
    pub transcript: Option<Transcript>,
}

/// What the model is given: the conversation so far, the end of the screen,
/// and how the user answered similar agent messages before.
fn prompt(screen: &str, agent: &Agent) -> String {
    let conversation = agent
        .transcript
        .as_ref()
        .and_then(Conversation::read)
        .unwrap_or_default();
    let mut text = String::new();
    if !conversation.asked.is_empty() {
        text.push_str("This conversation, the developer's latest messages, oldest first:\n");
        for message in &conversation.asked {
            text.push_str(&format!("- {}\n", clip_start(message, 300)));
        }
        text.push('\n');
    }
    let reply = conversation.reply.trim();
    if reply.is_empty() {
        text.push_str("The agent's terminal now:\n");
        text.push_str(clip_end(screen.trim_end(), REPLY_CHARS));
    } else {
        text.push_str("The agent's last reply (end):\n");
        text.push_str(clip_end(reply, REPLY_CHARS));
        // Questions asked through menus show on screen, not in the reply.
        text.push_str("\n\nThe terminal's last lines:\n");
        let lines: Vec<&str> = screen.trim_end().lines().collect();
        text.push_str(&lines[lines.len().saturating_sub(SCREEN_LINES)..].join("\n"));
    }
    text.push('\n');
    let latest = if reply.is_empty() { screen } else { reply };
    let similar = similar_replies(&agent.root, latest);
    if !similar.is_empty() {
        text.push_str("\nHow this developer replied to similar agent messages before:\n");
        for pair in similar {
            text.push_str(&format!(
                "- Agent ended: \"...{}\"\n  Developer replied: \"{}\"\n",
                pair.reply_end, pair.next
            ));
        }
    }
    text.push_str("\nPredict their next message.");
    text
}

/// How much of the agent's last reply the model is shown, and how many of
/// the screen's last lines.
const REPLY_CHARS: usize = 2500;
const SCREEN_LINES: usize = 15;
/// How many of the user's latest messages in the conversation are shown.
const ASKED: usize = 4;
/// How much of a conversation's end is read: enough for the latest turns.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;

/// The end of a conversation: what the user asked lately and what the
/// agent said since.
#[derive(Default)]
struct Conversation {
    asked: Vec<String>,
    reply: String,
}

impl Conversation {
    fn read(transcript: &Transcript) -> Option<Self> {
        let turns = match transcript {
            Transcript::Claude(path) => claude_turns(&read_tail(path, TAIL_BYTES)?),
            Transcript::Codex(path) => codex_turns(&read_tail(path, TAIL_BYTES)?),
        };
        let mut conversation = Self::default();
        let last_asked = turns.iter().rposition(|turn| turn.from_user);
        conversation.asked = turns
            .iter()
            .filter(|turn| turn.from_user)
            .map(|turn| turn.text.clone())
            .collect();
        let skip = conversation.asked.len().saturating_sub(ASKED);
        conversation.asked.drain(..skip);
        conversation.reply = turns[last_asked.map_or(0, |at| at + 1)..]
            .iter()
            .map(|turn| turn.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        Some(conversation)
    }
}

/// One message in a conversation.
struct Turn {
    from_user: bool,
    text: String,
}

/// What the user typed and what the agent wrote, in order, from a Claude
/// Code transcript. Tool calls, tool output and notes Claude Code adds
/// itself are left out.
fn claude_turns(text: &str) -> Vec<Turn> {
    let mut turns = Vec::new();
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry["isSidechain"] == true || entry["isMeta"] == true {
            continue;
        }
        let content = &entry["message"]["content"];
        match entry["type"].as_str() {
            Some("user") => {
                let typed = match content {
                    Value::String(text) => Some(text.clone()),
                    Value::Array(items) => {
                        if items.iter().any(|item| item["type"] == "tool_result") {
                            None
                        } else {
                            Some(joined_text(items, "text"))
                        }
                    }
                    _ => None,
                };
                if let Some(text) = typed.map(|text| text.trim().to_owned())
                    && is_typed(&text)
                {
                    turns.push(Turn {
                        from_user: true,
                        text,
                    });
                }
            }
            Some("assistant") => {
                if let Value::Array(items) = content {
                    let text = joined_text(items, "text");
                    if !text.trim().is_empty() {
                        turns.push(Turn {
                            from_user: false,
                            text: text.trim().to_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    turns
}

/// The same from a Codex rollout.
fn codex_turns(text: &str) -> Vec<Turn> {
    let mut turns = Vec::new();
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let payload = &entry["payload"];
        if entry["type"] != "response_item" || payload["type"] != "message" {
            continue;
        }
        let Value::Array(items) = &payload["content"] else {
            continue;
        };
        let (from_user, kind) = match payload["role"].as_str() {
            Some("user") => (true, "input_text"),
            Some("assistant") => (false, "output_text"),
            _ => continue,
        };
        let text = joined_text(items, kind).trim().to_owned();
        if text.is_empty() || (from_user && !is_typed(&text)) {
            continue;
        }
        turns.push(Turn { from_user, text });
    }
    turns
}

fn joined_text(items: &[Value], kind: &str) -> String {
    items
        .iter()
        .filter(|item| item["type"] == kind)
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a user message is something the user typed, not a note the
/// agent's program added (command output, interruptions, context).
fn is_typed(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('<')
        && !text.starts_with("[Request interrupted")
        && !text.starts_with("Caveat:")
}

/// The last `bytes` of a file, from the first whole line on.
fn read_tail(path: &Path, bytes: u64) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer).ok()?;
    let text = String::from_utf8_lossy(&buffer).into_owned();
    Some(if start > 0 {
        text.split_once('\n').map(|(_, rest)| rest.to_owned()).unwrap_or_default()
    } else {
        text
    })
}

fn clip_end(text: &str, chars: usize) -> &str {
    let count = text.chars().count();
    if count <= chars {
        return text;
    }
    let skip = text.char_indices().nth(count - chars).map_or(0, |(at, _)| at);
    &text[skip..]
}

fn clip_start(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// A past moment: how an agent message ended and what the user sent next.
struct Pair {
    reply_end: String,
    words: HashSet<String>,
    next: String,
}

/// How much of a reply's end is compared, and shown.
const COMPARED_CHARS: usize = 300;
const SHOWN_CHARS: usize = 160;
/// How alike two reply endings must be, as shared words over all words,
/// for the earlier one to count as similar.
const SIMILAR: f32 = 0.12;
/// How many similar moments the model is shown.
const SIMILAR_SHOWN: usize = 3;
/// How many of a project's newest conversations are searched.
const CONVERSATIONS: usize = 40;

/// The user's replies to agent messages most like `latest`, from the
/// project's earlier Claude Code conversations.
fn similar_replies(root: &Path, latest: &str) -> Vec<Arc<Pair>> {
    let pairs = project_pairs(root);
    let words = words(clip_end(latest, COMPARED_CHARS));
    if words.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(f32, &Arc<Pair>)> = pairs
        .iter()
        .filter_map(|pair| {
            let shared = pair.words.intersection(&words).count() as f32;
            let all = pair.words.union(&words).count() as f32;
            let score = shared / all.max(1.0);
            (score >= SIMILAR).then_some((score, pair))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored
        .into_iter()
        .take(SIMILAR_SHOWN)
        .map(|(_, pair)| Arc::clone(pair))
        .collect()
}

fn words(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Every reply-and-answer moment in a project's recent conversations,
/// read again every [`REFRESH`].
fn project_pairs(root: &Path) -> Arc<Vec<Arc<Pair>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, Arc<Vec<Arc<Pair>>>)>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some((read, pairs)) = cache.lock().unwrap().get(root)
        && read.elapsed() < REFRESH
    {
        return Arc::clone(pairs);
    }
    let pairs = Arc::new(read_pairs(root));
    cache
        .lock()
        .unwrap()
        .insert(root.to_owned(), (Instant::now(), Arc::clone(&pairs)));
    pairs
}

fn read_pairs(root: &Path) -> Vec<Arc<Pair>> {
    let Some(home) = std::env::home_dir() else {
        return Vec::new();
    };
    // Claude Code names a project's folder after its path, with every
    // character other than a letter or digit made a dash.
    let folder: String = root
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let mut transcripts: Vec<(std::time::SystemTime, PathBuf)> =
        std::fs::read_dir(home.join(".claude/projects").join(folder))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "jsonl"))
            .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
            .collect();
    transcripts.sort_by(|a, b| b.0.cmp(&a.0));
    let mut pairs = Vec::new();
    for (_, path) in transcripts.into_iter().take(CONVERSATIONS) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let turns = claude_turns(&text);
        for window in turns.windows(2) {
            let [reply, next] = window else {
                continue;
            };
            if reply.from_user
                || !next.from_user
                || next.text.chars().count() > LONGEST
                // Shell commands answer the moment they were typed in, not
                // the agent.
                || next.text.starts_with('!')
                || is_forbidden(&next.text)
            {
                continue;
            }
            let end = clip_end(&reply.text, COMPARED_CHARS);
            pairs.push(Arc::new(Pair {
                reply_end: clip_end(end, SHOWN_CHARS)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                words: words(end),
                next: next.text.split_whitespace().collect::<Vec<_>>().join(" "),
            }));
        }
    }
    pairs
}
