//! One-sentence descriptions of what each connection in the map is for,
//! written by the local model.
//!
//! A description is stored under a fingerprint of the code it describes: the
//! import lines, the lines that use the imported names, and the signatures
//! used. Nothing about where the checkout lives goes into the fingerprint, so
//! several worktrees of one repository share descriptions wherever their code
//! is the same, and each keeps its own where it differs. When a file changes,
//! the fingerprints of its connections are worked out again; only the ones
//! that come out different are sent back to the model.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, SystemTime};

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::inkling::{ConnectionUse, Inkling, Priority};

use super::external;
use super::project::{Project, View};

/// How often the worker looks for answers from the model.
const POLL: Duration = Duration::from_millis(150);
/// Files larger than this are not read for excerpts.
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// References read when a connection bundles many imports.
const MAX_REFERENCES: usize = 150;
/// References shown to the model; the fingerprint still covers all read.
const SHOWN_REFERENCES: usize = 10;
const MAX_NAMES: usize = 8;
const MAX_USES: usize = 5;
const MAX_SIGNATURES: usize = 5;
const MAX_LINE: usize = 140;
/// Longest request sent to the model, in characters.
const MAX_REQUEST: usize = 4000;

/// What is known about one connection of the current view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Note {
    /// Nobody has asked for a description yet.
    None,
    /// The model has been asked.
    Pending,
    /// The description, and how important the connection is from 1 to 4,
    /// once the model has rated it.
    Ready(String, Option<u8>),
    Failed,
}

/// What a description is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Slot {
    /// A connection between the view's own files or folders, by position
    /// among the view's connections.
    Edge(usize),
    /// A connection from a file or folder, by its box in the view, to an
    /// outside service, by its key.
    ServiceUse(usize, String),
    /// An outside service as a whole.
    Service(String),
}

/// One line of code behind a connection, with paths relative to the project
/// root.
enum Evidence {
    Import {
        source: PathBuf,
        target: PathBuf,
        line: usize,
        /// What the target file does, if the model has already said.
        target_brief: Option<String>,
    },
    /// A place where a file talks to an outside service.
    ServiceUse {
        source: PathBuf,
        line: usize,
        /// The service's name and kind, as in "GitHub (source control)".
        service: String,
    },
}

struct Request {
    generation: u64,
    slot: Slot,
    /// "workspace → inkling", for the model's queue.
    caption: String,
    evidence: Vec<Evidence>,
    /// How soon the model should get to it.
    priority: Priority,
    /// Ask for a few words rather than a sentence, to label a box.
    brief: bool,
    /// Connections in the view that go to the same target, this one
    /// included. A target many parts use the same way matters less.
    shared_by: usize,
}

type Update = (u64, Slot, Note);

pub(super) struct Links {
    requests: Sender<Request>,
    updates: Receiver<Update>,
    stopped: Arc<AtomicBool>,
    /// Bumped on every change of view; answers for older views are dropped.
    generation: u64,
    /// One entry per connection of the view, outside services included.
    notes: Vec<Note>,
    /// Connections to outside services, by source box and service key. The
    /// view renumbers these whenever its services are refreshed, so they are
    /// kept by what they join and copied into `notes` after each refresh.
    service_uses: HashMap<(usize, String), Note>,
    /// Where each of those sits among the view's connections right now.
    service_edges: HashMap<(usize, String), usize>,
    /// The outside services themselves, by key.
    services: HashMap<String, Note>,
}

impl Links {
    pub fn start(project: &Project, inkling: &Inkling, ctx: &egui::Context) -> Self {
        let (requests, incoming) = mpsc::channel();
        let (outgoing, updates) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            root: project.root.clone(),
            inkling: inkling.clone(),
            ctx: ctx.clone(),
            stopped: Arc::clone(&stopped),
            cache: Cache::local(),
            sources: HashMap::new(),
            pending: Vec::new(),
            generation: 0,
        };
        std::thread::spawn(move || worker.run(incoming, outgoing));
        Self {
            requests,
            updates,
            stopped,
            generation: 0,
            notes: Vec::new(),
            service_uses: HashMap::new(),
            service_edges: HashMap::new(),
            services: HashMap::new(),
        }
    }

    /// Starts over for a new view. Every connection is described ahead of
    /// being selected: those between folders first, then those between files.
    pub fn begin_view(&mut self, project: &Project, view: &View) {
        self.generation += 1;
        self.notes = vec![Note::None; view.external_edge_start];
        self.service_uses.clear();
        self.services.clear();
        for edge in 0..view.external_edge_start {
            self.request_edge(project, view, edge, background(view, edge));
        }
        self.sync_services(project, view);
    }

    /// Brings the outside services and their connections in line with the
    /// view, after it has added, removed or renumbered them. Ones not seen
    /// before are sent to be described.
    pub fn sync_services(&mut self, project: &Project, view: &View) {
        self.notes.truncate(view.external_edge_start);
        self.notes.resize(view.external_edge_start, Note::None);
        self.service_edges.clear();
        for edge in view.external_edge_start..view.edges.len() {
            let from = view.edges[edge].from;
            let Some(key) = view.service(view.edges[edge].to).map(|service| service.key.clone())
            else {
                self.notes.push(Note::None);
                continue;
            };
            let key = (from, key);
            if !self.service_uses.contains_key(&key) {
                self.request_service_use(project, view, edge, Priority::FileConnection);
            }
            self.notes
                .push(self.service_uses.get(&key).cloned().unwrap_or(Note::None));
            self.service_edges.insert(key, edge);
        }
        for node in view.external_node_start..view.nodes.len() {
            if let Some(service) = view.service(node)
                && !self.services.contains_key(&service.key)
            {
                self.request_service(project, view, node, Priority::GroupConnection);
            }
        }
    }

    /// Describes the connection the user has just selected, ahead of
    /// everything else the model has waiting.
    pub fn select(&mut self, project: &Project, view: &View, edge: usize) {
        if !matches!(self.notes.get(edge), Some(Note::None | Note::Pending | Note::Failed)) {
            return;
        }
        if edge < view.external_edge_start {
            self.request_edge(project, view, edge, Priority::Selected);
        } else {
            self.request_service_use(project, view, edge, Priority::Selected);
        }
    }

    /// Describes the outside service the user has just selected, ahead of
    /// everything else.
    pub fn select_service(&mut self, project: &Project, view: &View, node: usize) {
        let described = view
            .service(node)
            .and_then(|service| self.services.get(&service.key))
            .is_some_and(|note| matches!(note, Note::Ready(..)));
        if !described {
            self.request_service(project, view, node, Priority::Selected);
        }
    }

    /// What an outside service is used for, if the model has been asked.
    pub fn service_note(&self, key: &str) -> Option<&Note> {
        self.services.get(key)
    }

    /// Looks again at the described connections that involve `files`. A
    /// connection whose code is unchanged keeps its description.
    pub fn files_changed(&mut self, project: &Project, view: &View, files: &[usize]) {
        let mut services = Vec::new();
        for edge in 0..self.notes.len().min(view.edges.len()) {
            let touched = view.edges[edge].references.iter().any(|reference| {
                files.contains(&reference.source)
                    || reference.target.is_some_and(|target| files.contains(&target))
            });
            if !touched || self.notes[edge] == Note::None {
                continue;
            }
            if edge < view.external_edge_start {
                self.request_edge(project, view, edge, background(view, edge));
            } else {
                self.request_service_use(project, view, edge, Priority::FileConnection);
                services.push(view.edges[edge].to);
            }
        }
        services.sort_unstable();
        services.dedup();
        for node in services {
            self.request_service(project, view, node, Priority::GroupConnection);
        }
    }

    /// Asks for a connection between the view's own files or folders.
    fn request_edge(&mut self, project: &Project, view: &View, edge: usize, priority: Priority) {
        let evidence: Vec<Evidence> = view.edges[edge]
            .references
            .iter()
            .take(MAX_REFERENCES)
            .filter_map(|reference| {
                let target = reference.target?;
                Some(Evidence::Import {
                    source: project.file_path(reference.source).to_owned(),
                    target: project.file_path(target).to_owned(),
                    line: reference.line,
                    target_brief: project.brief(target).map(str::to_owned),
                })
            })
            .collect();
        if evidence.is_empty() {
            return;
        }
        // A description already on screen stays until its replacement arrives.
        if matches!(self.notes[edge], Note::None | Note::Failed) {
            self.notes[edge] = Note::Pending;
        }
        let _ = self.requests.send(Request {
            generation: self.generation,
            slot: Slot::Edge(edge),
            caption: view.edge_caption(edge),
            evidence,
            priority,
            brief: false,
            shared_by: shared_by(view, edge),
        });
    }

    /// Asks for a connection from a file or folder to an outside service.
    fn request_service_use(
        &mut self,
        project: &Project,
        view: &View,
        edge: usize,
        priority: Priority,
    ) {
        let Some(service) = view.service(view.edges[edge].to) else {
            return;
        };
        let name = format!("{} ({})", service.name, external::label(service.kind));
        let evidence: Vec<Evidence> = view.edges[edge]
            .references
            .iter()
            .take(MAX_REFERENCES)
            .map(|reference| Evidence::ServiceUse {
                source: project.file_path(reference.source).to_owned(),
                line: reference.line,
                service: name.clone(),
            })
            .collect();
        if evidence.is_empty() {
            return;
        }
        let key = (view.edges[edge].from, service.key.clone());
        let note = self.service_uses.entry(key.clone()).or_insert(Note::None);
        if matches!(note, Note::None | Note::Failed) {
            *note = Note::Pending;
            if let Some(slot) = self.notes.get_mut(edge) {
                *slot = Note::Pending;
            }
        }
        let _ = self.requests.send(Request {
            generation: self.generation,
            slot: Slot::ServiceUse(key.0, key.1),
            caption: view.edge_caption(edge),
            evidence,
            priority,
            brief: false,
            shared_by: shared_by(view, edge),
        });
    }

    /// Asks what the project as a whole uses an outside service for.
    fn request_service(&mut self, project: &Project, view: &View, node: usize, priority: Priority) {
        let Some(service) = view.service(node) else {
            return;
        };
        let name = format!("{} ({})", service.name, external::label(service.kind));
        let evidence: Vec<Evidence> = view.edges[view.external_edge_start..]
            .iter()
            .filter(|edge| edge.to == node)
            .flat_map(|edge| &edge.references)
            .take(MAX_REFERENCES)
            .map(|reference| Evidence::ServiceUse {
                source: project.file_path(reference.source).to_owned(),
                line: reference.line,
                service: name.clone(),
            })
            .collect();
        if evidence.is_empty() {
            return;
        }
        let note = self.services.entry(service.key.clone()).or_insert(Note::None);
        if matches!(note, Note::None | Note::Failed) {
            *note = Note::Pending;
        }
        let _ = self.requests.send(Request {
            generation: self.generation,
            slot: Slot::Service(service.key.clone()),
            caption: service.name.clone(),
            evidence,
            priority,
            brief: true,
            shared_by: 1,
        });
    }

    /// Takes in what the worker has found since the last call.
    pub fn take_updates(&mut self) {
        for (generation, slot, note) in self.updates.try_iter() {
            if generation != self.generation {
                continue;
            }
            match slot {
                Slot::Edge(edge) => {
                    if let Some(slot) = self.notes.get_mut(edge) {
                        *slot = note;
                    }
                }
                Slot::ServiceUse(from, key) => {
                    let key = (from, key);
                    if let Some(slot) = self
                        .service_edges
                        .get(&key)
                        .and_then(|edge| self.notes.get_mut(*edge))
                    {
                        *slot = note.clone();
                    }
                    self.service_uses.insert(key, note);
                }
                Slot::Service(key) => {
                    self.services.insert(key, note);
                }
            }
        }
    }

    /// One note per connection, in the order of the view's connections.
    pub fn notes(&self) -> &[Note] {
        &self.notes
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

/// Connections in `view` that end where `edge` does.
fn shared_by(view: &View, edge: usize) -> usize {
    let target = view.edges[edge].to;
    view.edges.iter().filter(|other| other.to == target).count()
}

/// How soon a connection nobody has selected is described.
fn background(view: &View, edge: usize) -> Priority {
    if view.is_bundle(edge) {
        Priority::GroupConnection
    } else {
        Priority::FileConnection
    }
}

/// A question put to the model and not yet answered.
struct Pending {
    fingerprint: String,
    priority: Priority,
    cancel: Arc<AtomicBool>,
    answer: Receiver<Result<ConnectionUse, String>>,
    /// What is waiting on this answer.
    waiting: Vec<(u64, Slot)>,
}

struct Worker {
    root: PathBuf,
    inkling: Inkling,
    ctx: egui::Context,
    stopped: Arc<AtomicBool>,
    cache: Cache,
    /// Source files read so far, with the stamp they were read at.
    sources: HashMap<PathBuf, (SystemTime, u64, Arc<String>)>,
    pending: Vec<Pending>,
    /// The newest view seen.
    generation: u64,
}

impl Worker {
    fn run(mut self, requests: Receiver<Request>, updates: Sender<Update>) {
        while !self.stopped.load(Ordering::Relaxed) {
            let mut changed = false;
            match requests.recv_timeout(POLL) {
                Ok(request) => {
                    changed |= self.handle(request, &updates);
                    for request in requests.try_iter() {
                        changed |= self.handle(request, &updates);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            changed |= self.collect(&updates);
            if changed {
                self.ctx.request_repaint();
            }
        }
        for pending in &self.pending {
            pending.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Answers from the cache if the code is one already described;
    /// otherwise asks the model. Returns true if an update was sent.
    fn handle(&mut self, request: Request, updates: &Sender<Update>) -> bool {
        if request.generation > self.generation {
            self.generation = request.generation;
            // Background work for a view no longer shown is not worth doing.
            self.pending.retain_mut(|pending| {
                pending
                    .waiting
                    .retain(|(generation, _)| *generation >= request.generation);
                let wanted = !pending.waiting.is_empty();
                if !wanted {
                    pending.cancel.store(true, Ordering::Relaxed);
                }
                wanted
            });
        }

        let slot = (request.generation, request.slot.clone());
        let usages: Vec<Usage> = request
            .evidence
            .iter()
            .filter_map(|evidence| self.usage(evidence))
            .collect();
        if usages.is_empty() {
            return updates.send((slot.0, slot.1, Note::Failed)).is_ok();
        }
        // A label and a sentence about the same code are kept apart.
        let mut fingerprint = fingerprint(&usages);
        let mut question = prompt(&request.caption, &usages);
        if request.shared_by > 1 {
            question.push_str(&format!(
                "\n{} connections in this part of the codebase lead to the same target.",
                request.shared_by
            ));
        }
        if request.brief {
            fingerprint.push_str("-brief");
            question.push_str("\nAnswer in at most 12 words.");
        }
        // A description kept from before connections were rated is shown
        // while the model rates it again.
        let mut shown = false;
        if let Some((text, importance)) = self.cache.load(&fingerprint) {
            let rated = importance.is_some();
            shown = updates.send((slot.0, slot.1.clone(), Note::Ready(text, importance))).is_ok();
            if rated {
                return shown;
            }
        }

        // The same code may already be on its way to the model.
        if let Some(pending) = self
            .pending
            .iter_mut()
            .find(|pending| pending.fingerprint == fingerprint)
        {
            if !pending.waiting.contains(&slot) {
                pending.waiting.push(slot.clone());
            }
            if request.priority < pending.priority {
                // Ask again further up the queue and drop the slower copy.
                pending.cancel.store(true, Ordering::Relaxed);
                pending.cancel = Arc::new(AtomicBool::new(false));
                pending.priority = request.priority;
                pending.answer = self.inkling.describe_connection(
                    question,
                    format!("Describe {}", request.caption),
                    request.priority,
                    Arc::clone(&pending.cancel),
                );
            }
        } else {
            let cancel = Arc::new(AtomicBool::new(false));
            let answer = self.inkling.describe_connection(
                question,
                format!("Describe {}", request.caption),
                request.priority,
                Arc::clone(&cancel),
            );
            self.pending.push(Pending {
                fingerprint,
                priority: request.priority,
                cancel,
                answer,
                waiting: vec![slot.clone()],
            });
        }
        if shown {
            return true;
        }
        updates.send((slot.0, slot.1, Note::Pending)).is_ok()
    }

    /// Passes on the model's answers that have arrived, and keeps them.
    fn collect(&mut self, updates: &Sender<Update>) -> bool {
        let mut changed = false;
        let mut index = 0;
        while index < self.pending.len() {
            let note = match self.pending[index].answer.try_recv() {
                Ok(Ok(answer)) => {
                    let _ = self.cache.store(
                        &self.pending[index].fingerprint,
                        &answer.text,
                        answer.importance,
                    );
                    Note::Ready(answer.text, Some(answer.importance))
                }
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => Note::Failed,
                Err(TryRecvError::Empty) => {
                    index += 1;
                    continue;
                }
            };
            let done = self.pending.swap_remove(index);
            for (generation, slot) in done.waiting {
                changed |= updates.send((generation, slot, note.clone())).is_ok();
            }
        }
        changed
    }

    /// The lines of code that make up one import: where it is declared, where
    /// it is used, and what it reaches for in the target.
    fn usage(&mut self, evidence: &Evidence) -> Option<Usage> {
        let (source_path, target_path, line, target_brief) = match evidence {
            Evidence::ServiceUse {
                source,
                line,
                service,
            } => return self.service_usage(source, *line, service),
            Evidence::Import {
                source,
                target,
                line,
                target_brief,
            } => (source, target, *line, target_brief),
        };
        let source = self.read(source_path)?;
        let target = self.read(target_path);
        let stem = module_name(target_path);

        let lines: Vec<&str> = source.lines().collect();
        // The recorded line may have moved since the project was scanned.
        let declared = line
            .checked_sub(1)
            .and_then(|index| lines.get(index))
            .filter(|line| is_import(line))
            .or_else(|| {
                lines
                    .iter()
                    .find(|line| is_import(line) && has_word(line, &stem))
            })
            .map(|line| clip(line))?;

        let mut names = identifiers(&declared);
        if !names.contains(&stem) {
            names.push(stem);
        }
        names.truncate(MAX_NAMES);
        let mentions = |line: &&str| names.iter().any(|name| has_word(line, name));

        let uses = lines
            .iter()
            .filter(|line| !is_import(line) && mentions(line))
            .take(MAX_USES)
            .map(|line| clip(line))
            .collect();
        let signatures = target
            .as_deref()
            .map(|target| {
                target
                    .lines()
                    .filter(|line| is_definition(line) && mentions(line))
                    .take(MAX_SIGNATURES)
                    .map(clip)
                    .collect()
            })
            .unwrap_or_default();

        Some(Usage {
            source: source_path.clone(),
            target: target_path.clone(),
            target_brief: target_brief.clone(),
            declared,
            uses,
            signatures,
            service: false,
        })
    }

    /// The lines around a place where a file talks to an outside service.
    fn service_usage(&mut self, source: &Path, line: usize, service: &str) -> Option<Usage> {
        let text = self.read(source)?;
        let lines: Vec<&str> = text.lines().collect();
        let at = line.checked_sub(1)?.min(lines.len().checked_sub(1)?);
        let uses: Vec<String> = lines[at.saturating_sub(2)..(at + 3).min(lines.len())]
            .iter()
            .map(|line| clip(line))
            .filter(|line| !line.is_empty())
            .collect();
        if uses.is_empty() {
            return None;
        }
        Some(Usage {
            source: source.to_owned(),
            target: PathBuf::from(format!("service:{service}")),
            target_brief: None,
            declared: service.to_owned(),
            uses,
            signatures: Vec::new(),
            service: true,
        })
    }

    /// A source file's text, read again only if the file has changed.
    fn read(&mut self, path: &Path) -> Option<Arc<String>> {
        let full = self.root.join(path);
        let meta = fs::metadata(&full).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return None;
        }
        let stamp = (meta.modified().ok()?, meta.len());
        if let Some((modified, bytes, text)) = self.sources.get(path)
            && (*modified, *bytes) == stamp
        {
            return Some(Arc::clone(text));
        }
        let text = Arc::new(fs::read_to_string(&full).ok()?);
        self.sources
            .insert(path.to_owned(), (stamp.0, stamp.1, Arc::clone(&text)));
        Some(text)
    }
}

/// The code behind one import.
struct Usage {
    source: PathBuf,
    target: PathBuf,
    target_brief: Option<String>,
    declared: String,
    uses: Vec<String>,
    signatures: Vec<String>,
    /// The target is an outside service rather than a file.
    service: bool,
}

/// What the model is shown about a connection.
fn prompt(caption: &str, usages: &[Usage]) -> String {
    let mut text = format!("Connection: {caption}\n");
    if usages.len() > SHOWN_REFERENCES {
        text.push_str(&format!(
            "{} imports in all; the first {SHOWN_REFERENCES} follow.\n",
            usages.len()
        ));
    }
    for usage in usages.iter().take(SHOWN_REFERENCES) {
        let mut block = if usage.service {
            format!(
                "\nSource: {}\nOutside service: {}\n",
                usage.source.display(),
                usage.declared
            )
        } else {
            format!(
                "\nSource: {}\nTarget: {}\n",
                usage.source.display(),
                usage.target.display()
            )
        };
        if let Some(brief) = &usage.target_brief {
            block.push_str(&format!("Target does: {brief}\n"));
        }
        if !usage.service {
            block.push_str(&format!("Import: {}\n", usage.declared));
        }
        // Fewer lines each when there are several imports to show.
        let detail = if usages.len() > 1 { 2 } else { MAX_USES };
        for (heading, lines) in [
            ("Used in source:", &usage.uses),
            ("Signatures in target:", &usage.signatures),
        ] {
            if !lines.is_empty() {
                block.push_str(heading);
                block.push('\n');
                for line in lines.iter().take(detail) {
                    block.push_str(&format!("  {line}\n"));
                }
            }
        }
        if text.len() + block.len() > MAX_REQUEST {
            break;
        }
        text.push_str(&block);
    }
    text
}

/// Identifies the code a description is about. Depends only on text and on
/// paths inside the project, never on where the project is checked out.
fn fingerprint(usages: &[Usage]) -> String {
    let mut parts: Vec<String> = usages
        .iter()
        .map(|usage| {
            format!(
                "{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}",
                usage.source.display(),
                usage.target.display(),
                usage.declared,
                usage.uses.join("\u{2}"),
                usage.signatures.join("\u{2}"),
            )
        })
        .collect();
    // The order imports were found in must not matter.
    parts.sort_unstable();
    let text = parts.join("\u{3}");
    // Two independent 64-bit hashes make an accidental match implausible.
    // FNV-1a is used because its result is the same in every build, which a
    // key kept on disk needs.
    let hash = |seed: u64| {
        text.bytes().fold(seed, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    };
    format!(
        "{:016x}{:016x}",
        hash(0xcbf2_9ce4_8422_2325),
        hash(0x8422_2325_cbf2_9ce4)
    )
}

/// The name a file is imported by: its stem, or its folder for `mod.rs` and
/// `index.*`.
fn module_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    if matches!(stem.as_str(), "mod" | "index" | "lib" | "main") {
        path.parent()
            .and_then(Path::file_name)
            .map_or(stem, |folder| folder.to_string_lossy().into_owned())
    } else {
        stem
    }
}

fn is_import(line: &str) -> bool {
    let line = line.trim_start();
    let line = line.strip_prefix("pub ").unwrap_or(line);
    let line = line
        .strip_prefix("pub(crate) ")
        .or_else(|| line.strip_prefix("pub(super) "))
        .unwrap_or(line);
    ["use ", "mod ", "import ", "import{", "export ", "from "]
        .iter()
        .any(|keyword| line.starts_with(keyword))
        || line.contains("require(")
}

fn is_definition(line: &str) -> bool {
    let mut words = line
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty());
    words
        .by_ref()
        .take(4)
        .any(|word| {
            matches!(
                word,
                "fn" | "struct"
                    | "enum"
                    | "trait"
                    | "type"
                    | "const"
                    | "static"
                    | "class"
                    | "function"
                    | "interface"
            )
        })
}

/// The names an import line brings in, leaving out the language's own words.
fn identifiers(line: &str) -> Vec<String> {
    const SKIP: [&str; 20] = [
        "use", "mod", "pub", "crate", "super", "self", "as", "import", "from", "export",
        "const", "let", "var", "require", "type", "default", "std", "src", "in", "await",
    ];
    let mut names: Vec<String> = Vec::new();
    for word in line.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if word.len() >= 3
            && !word.chars().next().is_some_and(|c| c.is_ascii_digit())
            && !SKIP.contains(&word)
            && !names.iter().any(|name| name == word)
        {
            names.push(word.to_owned());
        }
    }
    names
}

/// Whether `word` appears in `line` as a whole word.
fn has_word(line: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let is_part = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(word).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        !before.is_some_and(is_part) && !after.is_some_and(is_part)
    })
}

/// A line without its indentation, cut to a readable length.
fn clip(line: &str) -> String {
    let line = line.trim();
    match line.char_indices().nth(MAX_LINE) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// Descriptions kept on disk under their fingerprint.
struct Cache {
    directory: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
struct Stored {
    text: String,
    /// Missing in descriptions kept before connections were rated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    importance: Option<u8>,
}

impl Cache {
    fn local() -> Self {
        Self {
            directory: std::env::home_dir()
                .map(|home| home.join(".camux/code-map/connections/v1")),
        }
    }

    fn file(&self, fingerprint: &str) -> Option<PathBuf> {
        Some(
            self.directory
                .as_ref()?
                .join(&fingerprint[..2])
                .join(format!("{fingerprint}.json")),
        )
    }

    fn load(&self, fingerprint: &str) -> Option<(String, Option<u8>)> {
        let stored: Stored =
            serde_json::from_slice(&fs::read(self.file(fingerprint)?).ok()?).ok()?;
        Some((stored.text, stored.importance.map(|level| level.clamp(1, 4))))
    }

    fn store(&self, fingerprint: &str, text: &str, importance: u8) -> io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let Some(file) = self.file(fingerprint) else {
            return Ok(());
        };
        if let Some(directory) = file.parent() {
            fs::create_dir_all(directory)?;
        }
        // Written beside the final name and moved into place, so a reader
        // never sees half a file. Several camux windows may write at once.
        let temporary = file.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let written = serde_json::to_vec(&Stored {
            text: text.to_owned(),
            importance: Some(importance),
        })
        .map_err(io::Error::other)
        .and_then(|bytes| out.write_all(&bytes))
        .and_then(|()| fs::rename(&temporary, &file));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }
}
