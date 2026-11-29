use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};
use std::time::Duration;

use crate::inkling::{Inkling, MapSearch};
use eframe::egui;

use super::super::{
    external,
    project::{Kind, Project, View, read_source},
};
use super::Card;

const BATCH: usize = 6;
const EXCERPT_LINES: usize = 8;

struct Candidate {
    card: Card,
    name: String,
    kind: &'static str,
    path: Option<PathBuf>,
    description: String,
    connections: Vec<String>,
    evidence_lines: Vec<usize>,
}

struct Evidence {
    candidate: Candidate,
    lines: Vec<(usize, String)>,
    rank: usize,
}

pub(super) struct Match {
    pub card: Card,
    pub name: String,
    pub reason: String,
    pub citation: Option<String>,
}

pub(super) struct Request {
    pub question: String,
    pub total: usize,
    pub completed: usize,
    pub matches: Vec<Match>,
    pub error: Option<String>,
    pub cancelled: bool,
    updates: Option<Receiver<Result<Vec<Match>, String>>>,
    stop: Arc<AtomicBool>,
    failed: usize,
}

impl Request {
    pub fn start(
        ctx: &egui::Context,
        model: Option<&Inkling>,
        project: &Project,
        view: &View,
        cards: &[usize],
        question: String,
    ) -> Self {
        let mut request = Self {
            question,
            total: 0,
            completed: 0,
            matches: Vec::new(),
            error: None,
            cancelled: false,
            updates: None,
            stop: Arc::new(AtomicBool::new(false)),
            failed: 0,
        };
        if cards.is_empty() {
            request.error = Some("Bring some cards into view and try again.".into());
            return request;
        }
        let Some(model) = model.cloned() else {
            request.error = Some("The local Inkling model is unavailable.".into());
            return request;
        };
        let visible = cards.iter().copied().collect();
        let candidates = cards
            .iter()
            .map(|&id| candidate(project, view, id, &visible))
            .collect::<Vec<_>>();
        request.total = candidates.len().div_ceil(BATCH);
        let words = keywords(&request.question);
        let question = request.question.clone();
        let root = project.root.clone();
        let ctx = ctx.clone();
        let (send, updates) = mpsc::channel();
        request.updates = Some(updates);
        let stop = Arc::clone(&request.stop);
        let total = request.total;
        std::thread::spawn(move || {
            let mut evidence = Vec::with_capacity(candidates.len());
            for card in candidates {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                evidence.push(prepare(&root, card, &words));
            }
            evidence.sort_by_key(|card| Reverse(card.rank));
            // Search jobs have their own FIFO priority so likely matches arrive first.
            let jobs: Vec<_> = evidence
                .chunks(BATCH)
                .enumerate()
                .map(|(batch, cards)| {
                    (
                        cards,
                        model.search_map(
                            prompt(&question, cards),
                            batch + 1,
                            total,
                            Arc::clone(&stop),
                        ),
                    )
                })
                .collect();
            for (cards, answer) in jobs {
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let result = match answer.recv_timeout(Duration::from_millis(125)) {
                        Ok(result) => result.map(|answer| validated(cards, answer)),
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            Err("Inkling ended the search job.".into())
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    };
                    if send.send(result).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    break;
                }
            }
        });
        request
    }

    pub fn running(&self) -> bool {
        self.updates.is_some()
    }

    pub fn cancel(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.updates = None;
        self.cancelled = true;
    }

    pub fn poll(&mut self) {
        while let Some(updates) = &self.updates {
            match updates.try_recv() {
                Ok(result) => {
                    self.completed += 1;
                    match result {
                        Ok(matches) => self.matches.extend(matches),
                        Err(error) => {
                            self.failed += 1;
                            self.error = Some(format!(
                                "{} failed. {error}",
                                super::super::quantity(self.failed, "job", "jobs")
                            ));
                        }
                    }
                    if self.completed >= self.total {
                        self.updates = None;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.updates = None;
                    self.error = Some("The search stopped before all jobs finished.".into());
                }
            }
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn candidate(project: &Project, view: &View, id: usize, visible: &HashSet<usize>) -> Candidate {
    let node = &view.nodes[id];
    let (kind, path, description) = match node.kind {
        Kind::File(file) => (
            "Source file",
            Some(project.file_path(file).to_path_buf()),
            project.explanation(file),
        ),
        Kind::Folder => ("Folder", None, node.summary.as_str()),
        Kind::External(_) => (
            external::label(view.service(id).unwrap().kind),
            None,
            node.summary.as_str(),
        ),
    };
    let adjacent: Vec<_> = view
        .edges
        .iter()
        .enumerate()
        .filter(|(index, edge)| {
            !view.is_bundle(*index)
                && (edge.from == id || edge.to == id)
                && visible.contains(&edge.from)
                && visible.contains(&edge.to)
        })
        .collect();
    let file = match node.kind {
        Kind::File(file) => Some(file),
        _ => None,
    };
    let mut evidence_lines: Vec<_> = adjacent
        .iter()
        .flat_map(|(_, edge)| &edge.references)
        .filter(|reference| Some(reference.source) == file)
        .map(|reference| reference.line)
        .collect();
    if let Some(file) = file {
        evidence_lines.extend(project.services_of(file).iter().map(|service| service.line));
    }
    Candidate {
        card: Card::at(view, id),
        name: view.node_label(id),
        kind,
        path,
        description: description.chars().take(240).collect(),
        connections: adjacent
            .into_iter()
            .take(8)
            .map(|(index, _)| view.edge_caption(index))
            .collect(),
        evidence_lines,
    }
}

fn prepare(root: &Path, candidate: Candidate, words: &[String]) -> Evidence {
    let source = candidate
        .path
        .as_deref()
        .and_then(|path| read_source(root, path).ok());
    let mut lines: Vec<_> = source
        .as_deref()
        .unwrap_or_default()
        .lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let line_number = i + 1;
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let words = hits(line, words);
            let code = external::code_line(line);
            let rank = (words * if code { 5 } else { 1 })
                + usize::from(candidate.evidence_lines.contains(&line_number)) * 3;
            (rank > 0 || (code && i < 16)).then_some((Reverse(rank), line_number, line))
        })
        .collect();
    lines.sort_unstable_by_key(|&(rank, line, _)| (rank, line));
    let details = hits(&candidate.name, words) + hits(&candidate.description, words);
    let rank = details * 3 + lines.first().map_or(0, |(Reverse(rank), _, _)| *rank);
    let mut evidence: Vec<_> = lines
        .into_iter()
        .take(EXCERPT_LINES)
        .map(|(_, line, text)| (line, text.chars().take(190).collect()))
        .collect();
    evidence.sort_unstable_by_key(|&(line, _)| line);
    Evidence {
        candidate,
        lines: evidence,
        rank,
    }
}

fn prompt(question: &str, cards: &[Evidence]) -> String {
    let mut text = format!("Question\n{question}\n\nCards within the current map viewport\n");
    for (index, evidence) in cards.iter().enumerate() {
        let card = &evidence.candidate;
        text.push_str(&format!(
            "\nCard {} — {} ({})\n",
            index + 1,
            card.name,
            card.kind
        ));
        if let Some(path) = &card.path {
            text.push_str(&format!("{}\n", path.display()));
        }
        if !card.description.is_empty() {
            text.push_str(&format!("Description: {}\n", card.description));
        }
        for connection in &card.connections {
            text.push_str(&format!("Connection: {connection}\n"));
        }
        for (line, source) in &evidence.lines {
            text.push_str(&format!("{line}: {source}\n"));
        }
    }
    text
}

fn validated(cards: &[Evidence], answer: MapSearch) -> Vec<Match> {
    let mut seen = HashSet::new();
    answer
        .matches
        .into_iter()
        .filter_map(|entry| {
            let evidence = cards.get(entry.card.checked_sub(1)?)?;
            let reason = entry
                .reason
                .split_whitespace()
                .take(16)
                .collect::<Vec<_>>()
                .join(" ");
            let candidate = &evidence.candidate;
            let citation = if entry.line == 0 {
                None
            } else {
                let path = candidate.path.as_ref()?;
                let (line, source) = evidence
                    .lines
                    .iter()
                    .find(|(line, _)| *line == entry.line)?;
                Some(format!("{}:{line}\n{source}", path.display()))
            };
            if reason.is_empty() || !seen.insert(entry.card) {
                return None;
            }
            Some(Match {
                card: candidate.card.clone(),
                name: candidate.name.clone(),
                reason,
                citation,
            })
        })
        .collect()
}

fn hits(text: &str, words: &[String]) -> usize {
    let lowercase = text.to_lowercase();
    words
        .iter()
        .filter(|word| lowercase.contains(word.as_str()))
        .count()
}

fn keywords(question: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for word in question
        .to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
    {
        let aliases: &[&str] = match word {
            "write" | "writes" | "writing" | "written" => &[
                "write", "insert", "update", "upsert", "delete", "persist", "save", "mutate",
            ],
            "database" | "databases" | "db" => &["database", "sql", "postgres", "redis", "mongo"],
            "pr" | "prs" => &["pull", "request", "github"],
            "fetches" | "fetched" | "fetching" => &["fetch"],
            "what" | "where" | "which" | "does" | "that" | "this" | "from" | "file" | "files"
            | "the" | "how" | "" => &[],
            word if word.chars().count() >= 3 => {
                terms.push(word.to_owned());
                &[]
            }
            _ => &[],
        };
        terms.extend(aliases.iter().map(|word| (*word).to_owned()));
    }
    terms.sort_unstable();
    terms.dedup();
    terms
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inkling::MapMatch;

    #[test]
    fn completed_jobs_publish_only_matches_with_valid_card_ids_and_source_lines() {
        let card = Evidence {
            candidate: Candidate {
                card: Card::File(3),
                name: "writer.rs".into(),
                kind: "Source file",
                path: Some(PathBuf::from("writer.rs")),
                description: String::new(),
                connections: Vec::new(),
                evidence_lines: Vec::new(),
            },
            lines: vec![(
                7,
                "sqlx::query(\"INSERT INTO accounts VALUES ($1)\")".into(),
            )],
            rank: 0,
        };
        let found = |card, line| MapMatch {
            card,
            line,
            reason: "Inserts rows into accounts.".into(),
        };
        let response = validated(
            &[card],
            MapSearch {
                matches: vec![found(2, 7), found(1, 5), found(1, 7), found(1, 7)],
            },
        );
        let (send, updates) = mpsc::channel();
        let mut request = Request {
            question: "What writes to a database?".into(),
            total: 2,
            completed: 0,
            matches: Vec::new(),
            error: None,
            cancelled: false,
            updates: Some(updates),
            stop: Arc::new(AtomicBool::new(false)),
            failed: 0,
        };
        send.send(Ok(response)).unwrap();
        request.poll();
        assert_eq!(request.completed, 1);
        assert!(request.running());
        assert_eq!(request.matches.len(), 1);
        assert!(
            request.matches[0]
                .citation
                .as_deref()
                .unwrap()
                .starts_with("writer.rs:7\n")
        );
        send.send(Ok(Vec::new())).unwrap();
        request.poll();
        assert_eq!(request.completed, 2);
        assert!(!request.running());
    }
}
