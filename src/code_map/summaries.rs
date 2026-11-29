//! Watches the indexed files and keeps their local Inkling summaries current.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::inkling::{FileSummary, Inkling, ServiceUse};

use super::project::{Project, open_source};
use super::{data_objects, external};

const CHECK_INTERVAL: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(200);
const EDIT_SETTLE: Duration = Duration::from_millis(600);
const RETRY_DELAY: Duration = Duration::from_secs(30);
const EXCERPT_LIMIT: u64 = 14_000;

pub(super) type Update = (usize, Option<FileSummary>, Option<Vec<ServiceUse>>);

pub(super) struct Summaries {
    updates: Receiver<Vec<Update>>,
    priorities: Sender<Vec<usize>>,
    cancelled: Arc<AtomicBool>,
}

impl Summaries {
    pub fn watch(project: &Project, inkling: &Inkling, ctx: &egui::Context) -> Self {
        let (updates, changes) = mpsc::channel();
        let (priorities, priority_updates) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let inkling = inkling.clone();
        let ctx = ctx.clone();
        let paths = project.file_paths().map(Path::to_owned).collect::<Vec<_>>();
        let root = project.root.clone();
        let active = Arc::clone(&cancelled);
        std::thread::spawn(move || {
            let files = paths
                .into_iter()
                .map(|path| WatchedFile {
                    path,
                    stamp: None,
                    summarized: false,
                })
                .collect();
            let mut watch = Watch {
                root,
                files,
                queue: BTreeMap::new(),
                cache: Cache::local(),
            };
            let mut urgent = Vec::new();
            let mut pending = None;
            let mut check_at = Instant::now();
            let mut retry_at = check_at;
            while !active.load(Ordering::Relaxed) {
                let now = Instant::now();
                let mut batch = Vec::new();
                if now >= check_at {
                    watch.refresh(now, &mut batch);
                    check_at = Instant::now() + CHECK_INTERVAL;
                }
                if let Some(job) = &pending
                    && let Some(ready) = receive(job)
                {
                    let job = pending.take().unwrap();
                    if !watch.finish(job, ready, &mut batch) {
                        retry_at = Instant::now() + RETRY_DELAY;
                    }
                }
                if !batch.is_empty() {
                    if updates.send(batch).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
                if let Some(files) = priority_updates.try_iter().last() {
                    urgent = files;
                }
                if pending.is_none() && now >= retry_at {
                    pending = watch.start(now, &urgent, &inkling, &active);
                }
                match priority_updates.recv_timeout(POLL_INTERVAL) {
                    Ok(files) => urgent = priority_updates.try_iter().last().unwrap_or(files),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        Self {
            updates: changes,
            priorities,
            cancelled,
        }
    }

    pub fn prioritize(&self, files: Vec<usize>) {
        let _ = self.priorities.send(files);
    }

    pub fn take_updates(&self) -> impl Iterator<Item = Update> + '_ {
        self.updates.try_iter().flatten()
    }
}

impl Drop for Summaries {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn from_metadata(meta: &fs::Metadata) -> Option<Self> {
        meta.is_file().then(|| Self {
            device: meta.dev(),
            inode: meta.ino(),
            bytes: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    fn read(path: &Path) -> Option<Self> {
        Self::from_metadata(&fs::symlink_metadata(path).ok()?)
    }
}

struct WatchedFile {
    path: PathBuf,
    stamp: Option<Stamp>,
    summarized: bool,
}

struct Pending {
    id: usize,
    stamp: Stamp,
    answer: Receiver<Result<FileSummary, String>>,
}

fn receive(job: &Pending) -> Option<Result<FileSummary, String>> {
    match job.answer.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err("Inkling stopped".into())),
    }
}

struct Watch {
    root: PathBuf,
    files: Vec<WatchedFile>,
    queue: BTreeMap<usize, Instant>,
    cache: Cache,
}

impl Watch {
    fn refresh(&mut self, now: Instant, batch: &mut Vec<Update>) {
        for (id, entry) in self.files.iter_mut().enumerate() {
            let path = self.root.join(&entry.path);
            let stamp = Stamp::read(&path);
            if entry.stamp == stamp {
                continue;
            }
            let changed = entry.stamp.is_some();
            entry.stamp = stamp;
            self.queue.remove(&id);

            let cached = stamp.and_then(|stamp| self.cache.load(&path, stamp));
            let has_services = cached
                .as_ref()
                .is_some_and(|summary| summary.services.is_some());
            let complete = has_services
                && cached
                    .as_ref()
                    .is_some_and(|summary| summary.data_objects.is_some());
            if cached.is_some() || entry.summarized || changed {
                let detected = (changed && !has_services).then(|| {
                    reference_source(&self.root, &entry.path)
                        .map(|source| external::detect(&source, Vec::new()))
                        .unwrap_or_default()
                });
                entry.summarized = cached.is_some();
                batch.push((id, cached, detected));
            }
            if stamp.is_some() && !complete {
                self.queue
                    .insert(id, if changed { now + EDIT_SETTLE } else { now });
            }
        }
    }

    fn start(
        &mut self,
        now: Instant,
        urgent: &[usize],
        inkling: &Inkling,
        cancelled: &Arc<AtomicBool>,
    ) -> Option<Pending> {
        let id = urgent
            .iter()
            .copied()
            .find(|id| self.queue.get(id).is_some_and(|&at| at <= now))
            .or_else(|| {
                self.queue
                    .iter()
                    .find_map(|(&id, &at)| (at <= now).then_some(id))
            })?;
        let entry = &self.files[id];
        let stamp = entry.stamp?;
        let Ok(text) = excerpt(&self.root, &entry.path, stamp) else {
            self.queue.insert(id, now + RETRY_DELAY);
            return None;
        };
        self.queue.remove(&id);
        Some(Pending {
            id,
            stamp,
            answer: inkling.describe_file(text, Arc::clone(cancelled)),
        })
    }

    fn finish(
        &mut self,
        job: Pending,
        result: Result<FileSummary, String>,
        batch: &mut Vec<Update>,
    ) -> bool {
        let entry = &mut self.files[job.id];
        let path = self.root.join(&entry.path);
        if entry.stamp != Some(job.stamp) || Stamp::read(&path) != Some(job.stamp) {
            return true;
        }
        match result {
            Ok(mut summary) => {
                let Ok(source) = reference_source(&self.root, &entry.path) else {
                    self.queue.insert(job.id, Instant::now() + RETRY_DELAY);
                    return false;
                };
                summary.services = Some(external::detect(
                    &source,
                    summary.services.take().unwrap_or_default(),
                ));
                summary.data_objects = Some(data_objects::verify(
                    &source,
                    summary.data_objects.take().unwrap_or_default(),
                ));
                if Stamp::read(&path) != Some(job.stamp) {
                    return true;
                }
                let _ = self.cache.store(&path, job.stamp, &summary);
                entry.summarized = true;
                batch.push((job.id, Some(summary), None));
                true
            }
            Err(_) => {
                self.queue.insert(job.id, Instant::now() + RETRY_DELAY);
                false
            }
        }
    }
}

fn reference_source(root: &Path, path: &Path) -> io::Result<String> {
    const REFERENCE_LIMIT: u64 = 2 * 1024 * 1024;
    let mut bytes = Vec::new();
    open_source(root, path)?
        .take(REFERENCE_LIMIT)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn excerpt(root: &Path, path: &Path, stamp: Stamp) -> io::Result<String> {
    let mut file = open_source(root, path)?;
    let matches =
        |file: &File| Ok::<_, io::Error>(Stamp::from_metadata(&file.metadata()?) == Some(stamp));
    if !matches(&file)? {
        return Err(io::Error::other(
            "Source changed while preparing the summary",
        ));
    }
    let mut text = format!("Project-relative path: {}\n", path.display());
    if stamp.bytes <= EXCERPT_LIMIT {
        text.push_str("Source:\n");
        text.push_str(&read_excerpt(&mut file, 0, stamp.bytes)?);
    } else {
        let chunk = EXCERPT_LIMIT / 3;
        for (name, offset) in [
            ("Beginning", 0),
            ("Middle", (stamp.bytes - chunk) / 2),
            ("End", stamp.bytes - chunk),
        ] {
            text.push_str(&format!("\n{name} excerpt:\n"));
            text.push_str(&read_excerpt(&mut file, offset, chunk)?);
        }
    }
    if !matches(&file)? {
        return Err(io::Error::other(
            "Source changed while preparing the summary",
        ));
    }
    Ok(text)
}

fn read_excerpt(file: &mut File, offset: u64, bytes: u64) -> io::Result<String> {
    file.seek(SeekFrom::Start(offset))?;
    let mut text = Vec::new();
    file.take(bytes).read_to_end(&mut text)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

struct Cache {
    directory: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
struct CachedSummary {
    path: Vec<u8>,
    stamp: Stamp,
    summary: FileSummary,
}

impl Cache {
    fn local() -> Self {
        Self {
            directory: std::env::home_dir().map(|home| home.join(".camux/code-map/summaries/v1")),
        }
    }

    fn key(&self, path: &Path) -> Option<PathBuf> {
        // The key keeps filenames short and portable. The stored path is also
        // checked on read, so a hash collision can never return the wrong summary.
        let key = path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .fold(0xcbf29ce484222325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
            });
        let name = format!("{key:016x}");
        Some(
            self.directory
                .as_ref()?
                .join(&name[..2])
                .join(format!("{name}.json")),
        )
    }

    fn load(&self, path: &Path, stamp: Stamp) -> Option<FileSummary> {
        let cache: CachedSummary =
            serde_json::from_reader(File::open(self.key(path)?).ok()?).ok()?;
        (cache.stamp == stamp && cache.path == path.as_os_str().as_encoded_bytes())
            .then_some(cache.summary)
    }

    fn store(&self, path: &Path, stamp: Stamp, summary: &FileSummary) -> io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let Some(key) = self.key(path) else {
            return Ok(());
        };
        fs::create_dir_all(key.parent().unwrap())?;
        let temporary = key.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| {
            serde_json::to_writer(
                &mut file,
                &CachedSummary {
                    path: path.as_os_str().as_encoded_bytes().to_vec(),
                    stamp,
                    summary: summary.clone(),
                },
            )
            .map_err(io::Error::other)?;
            file.flush()?;
            file.sync_all()?;
            fs::rename(&temporary, &key)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_invalidates_the_cache_and_discards_an_in_flight_summary() {
        let root = std::env::temp_dir().join(format!("camux-code-summary-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let path = root.join("sample.rs");
        fs::write(&path, "fn before() {}").unwrap();
        let stamp = Stamp::read(&path).unwrap();
        let sample = FileSummary {
            brief: "Declares the sample function used by callers".to_owned(),
            detail: "The source declares a single function with an empty body.".to_owned(),
            services: Some(Vec::new()),
            data_objects: Some(Vec::new()),
        };
        let cache = Cache {
            directory: Some(root.join("cache")),
        };
        let legacy = FileSummary {
            data_objects: None,
            ..sample.clone()
        };
        cache.store(&path, stamp, &legacy).unwrap();
        let mut watch = Watch {
            root: root.clone(),
            files: vec![WatchedFile {
                path: "sample.rs".into(),
                stamp: None,
                summarized: false,
            }],
            queue: BTreeMap::new(),
            cache,
        };
        let now = Instant::now();
        let mut changes = Vec::new();
        watch.refresh(now, &mut changes);
        assert_eq!(changes.pop().unwrap().1.unwrap().brief, sample.brief);
        assert_eq!(watch.queue[&0], now);
        watch.cache.store(&path, stamp, &sample).unwrap();
        watch.files[0].stamp = None;
        watch.refresh(now, &mut changes);
        assert!(changes.pop().unwrap().1.unwrap().data_objects.is_some());
        assert!(watch.queue.is_empty());

        // Replace the source with a new revision of the same length.
        fs::write(root.join("replacement"), "fn after_() {}").unwrap();
        fs::rename(root.join("replacement"), &path).unwrap();
        let (_, answer) = mpsc::channel();
        assert!(watch.finish(
            Pending {
                id: 0,
                stamp,
                answer
            },
            Ok(sample),
            &mut changes
        ));
        assert!(changes.is_empty());
        watch.refresh(now, &mut changes);
        assert!(matches!(changes.as_slice(), [(0, None, Some(services))] if services.is_empty()));
        assert_eq!(watch.queue[&0], now + EDIT_SETTLE);
        let new = Stamp::read(&path).unwrap();
        assert!(watch.cache.load(&path, new).is_none());
        assert!(
            excerpt(&root, Path::new("sample.rs"), new)
                .unwrap()
                .contains("fn after_() {}")
        );
        let regenerated = FileSummary {
            brief: "Declares the updated sample function".into(),
            detail: "The file defines the renamed function.".into(),
            services: Some(Vec::new()),
            data_objects: Some(Vec::new()),
        };
        let (_, answer) = mpsc::channel();
        assert!(watch.finish(
            Pending {
                id: 0,
                stamp: new,
                answer
            },
            Ok(regenerated.clone()),
            &mut changes,
        ));
        assert_eq!(
            watch.cache.load(&path, new).unwrap().brief,
            regenerated.brief
        );
        assert_eq!(
            changes.last().unwrap().1.as_ref().unwrap().detail,
            regenerated.detail
        );
        fs::remove_dir_all(root).unwrap();
    }
}
