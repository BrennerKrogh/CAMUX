use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::format::short_date;
use crate::inkling::{FileSummary, ServiceKind, ServiceUse};

use super::external;
use super::imports::{self, Dependency};

const MAX_FILES: usize = 24_000;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const PAGE_SIZE: usize = 16;
const PREVIEW_BUDGET: usize = 64;
const SERVICE_BUDGET: usize = 12;

pub(super) struct Project {
    pub root: PathBuf,
    files: Vec<SourceFile>,
    summaries: HashMap<usize, FileSummary>,
    pub limited: bool,
}

struct SourceFile {
    path: PathBuf,
    summary: String,
    card: FileCard,
    imports: Vec<Dependency>,
    services: Vec<ServiceUse>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Scope {
    pub name: String,
    pub directory: PathBuf,
    members: Vec<usize>,
}

pub(super) struct Node {
    pub scope: Scope,
    pub kind: Kind,
    pub parent: Option<usize>,
    pub children: Range<usize>,
    pub summary: String,
    pub fallback: String,
    pub file: Option<FileCard>,
}

#[derive(Clone, Default)]
pub(super) struct FileCard {
    pub lines: Option<usize>,
    pub created: Option<String>,
    pub updated: Option<String>,
    pub preview: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    File(usize),
    Folder,
    External(usize),
}

pub(super) struct Service {
    pub key: String,
    pub name: String,
    pub kind: ServiceKind,
    pub files: usize,
}

pub(super) struct View {
    pub scope: Scope,
    pub nodes: Vec<Node>,
    pub group_count: usize,
    pub page: usize,
    pub pages: usize,
    pub edges: Vec<Edge>,
    /// Cross-folder bundles follow the edges between individual cards.
    pub bundle_start: usize,
    pub external_node_start: usize,
    pub external_edge_start: usize,
    pub services: Vec<Service>,
    pub pinned_service: Option<String>,
}

#[derive(Default)]
pub(super) struct ChangedFiles {
    files: HashSet<usize>,
    directories: HashSet<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Edge {
    pub from: usize,
    pub to: usize,
    pub references: Vec<Reference>,
}

impl Edge {
    pub fn count(&self) -> usize {
        self.references.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Reference {
    pub source: usize,
    pub target: Option<usize>,
    pub line: usize,
}

pub(super) fn git_root(path: &Path) -> Option<PathBuf> {
    let output = git(path, &["rev-parse", "--show-toplevel"])?;
    let value = String::from_utf8(output).ok()?;
    Some(PathBuf::from(value.trim_end_matches(['\n', '\r'])))
}

fn git(path: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(path)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

impl Project {
    pub fn scan(path: &Path, from_pane: bool) -> Result<Self, String> {
        let root = if from_pane {
            git_root(path).unwrap_or_else(|| path.to_path_buf())
        } else {
            path.to_path_buf()
        };
        let root = root
            .canonicalize()
            .map_err(|error| format!("Cannot open {}. {error}", root.display()))?;
        if !root.is_dir() {
            return Err(format!(
                "{} is a file. Choose a project folder.",
                root.display()
            ));
        }
        let mut paths = if let Some(output) = git(
            &root,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        ) {
            output
                .split(|&byte| byte == 0)
                .filter_map(|bytes| {
                    let path = PathBuf::from(std::str::from_utf8(bytes).ok()?);
                    is_source(&path).then_some(path)
                })
                .take(MAX_FILES + 1)
                .collect()
        } else {
            let mut paths = Vec::new();
            collect_files(&root, Path::new(""), &mut paths)
                .map_err(|error| format!("Cannot read {}. {error}", root.display()))?;
            paths
        };
        paths.sort_unstable();
        paths.dedup();
        let limited = paths.len() > MAX_FILES;
        paths.truncate(MAX_FILES);
        let paths: Vec<_> = paths
            .into_iter()
            .filter_map(|path| {
                let meta = fs::symlink_metadata(root.join(&path)).ok()?;
                meta.is_file().then_some((path, meta))
            })
            .collect();
        let index = paths
            .iter()
            .enumerate()
            .map(|(id, (path, _))| (path.clone(), id))
            .collect();
        let files = paths
            .into_iter()
            .enumerate()
            .map(|(id, (path, meta))| {
                let mut card = FileCard {
                    created: meta.created().ok().and_then(short_date),
                    updated: meta.modified().ok().and_then(short_date),
                    ..Default::default()
                };
                let mut summary = String::new();
                let mut imports = Vec::new();
                let mut services = Vec::new();
                if let Ok((prefix, lines, complete)) = scan_content(&root, &path) {
                    card.lines = Some(lines);
                    let source = std::str::from_utf8(&prefix);
                    let preview = match source {
                        Ok(source) => source,
                        Err(error) => {
                            std::str::from_utf8(&prefix[..error.valid_up_to()]).unwrap_or_default()
                        }
                    };
                    summary = header_summary(preview).unwrap_or_default();
                    services = external::detect(preview, Vec::new());
                    let excerpt = preview
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .take(3)
                        .map(short_summary)
                        .collect::<Vec<_>>()
                        .join("\n");
                    card.preview = short_summary(&excerpt);
                    if complete && let Ok(source) = source {
                        imports = imports::dependencies(&path, source, &index);
                        imports.retain(|import| import.target != id);
                    }
                }
                SourceFile {
                    path,
                    summary,
                    card,
                    imports,
                    services,
                }
            })
            .collect();
        Ok(Self {
            root,
            files,
            summaries: HashMap::new(),
            limited,
        })
    }

    pub fn overview(&self) -> View {
        self.view(self.root_scope())
    }

    fn root_scope(&self) -> Scope {
        Scope {
            name: self
                .root
                .file_name()
                .unwrap_or(self.root.as_os_str())
                .to_string_lossy()
                .into_owned(),
            directory: PathBuf::new(),
            members: (0..self.files.len()).collect(),
        }
    }

    pub fn view(&self, scope: Scope) -> View {
        self.view_page(scope, 0)
    }

    pub fn view_page(&self, scope: Scope, page: usize) -> View {
        let groups = self.directory_entries(&scope);
        let pages = groups.len().div_ceil(PAGE_SIZE).max(1);
        let page = page.min(pages - 1);
        let mut nodes: Vec<_> = groups
            .into_iter()
            .skip(page * PAGE_SIZE)
            .take(PAGE_SIZE)
            .map(|(path, members)| self.entry_node(path, members, None))
            .collect();
        let group_count = nodes.len();
        let folders = nodes
            .iter()
            .filter(|node| node.kind == Kind::Folder)
            .count();
        let preview = (PREVIEW_BUDGET / folders.max(1)).min(PAGE_SIZE);

        for parent in 0..group_count {
            if nodes[parent].kind == Kind::Folder {
                let entries = self.directory_entries(&nodes[parent].scope);
                let start = nodes.len();
                nodes.extend(
                    entries
                        .into_iter()
                        .take(preview)
                        .map(|(path, members)| self.entry_node(path, members, Some(parent))),
                );
                nodes[parent].children = start..nodes.len();
            }
        }

        // Individual edges connect visible cards. Bundles count every import
        // between the visible folders, including the files outside the previews.
        let mut edges = self.connections(&owners(&nodes));
        let bundle_start = edges.len();
        let folders = nodes[..group_count]
            .iter()
            .enumerate()
            .filter(|(_, node)| node.kind == Kind::Folder)
            .flat_map(|(id, node)| node.scope.members.iter().map(move |&file| (file, id)))
            .collect();
        edges.extend(self.connections(&folders));
        let mut view = View {
            external_node_start: nodes.len(),
            external_edge_start: edges.len(),
            scope,
            nodes,
            group_count,
            page,
            pages,
            edges,
            bundle_start,
            services: Vec::new(),
            pinned_service: None,
        };
        self.attach_services(&mut view);
        view
    }

    pub fn attach_services(&self, view: &mut View) {
        view.nodes.truncate(view.external_node_start);
        view.edges.truncate(view.external_edge_start);
        let mut covered: HashMap<_, _> = view.nodes[..view.group_count]
            .iter()
            .enumerate()
            .flat_map(|(id, node)| node.scope.members.iter().map(move |&file| (file, id)))
            .collect();
        covered.extend(owners(&view.nodes));

        let mut by_service = BTreeMap::new();
        for (file, from) in covered {
            for usage in &self.files[file].services {
                let key = external::key(&usage.name);
                let (service, links) = by_service.entry(key.clone()).or_insert_with(|| {
                    (
                        Service {
                            key,
                            name: usage.name.clone(),
                            kind: usage.kind,
                            files: 0,
                        },
                        BTreeMap::<usize, Vec<Reference>>::new(),
                    )
                });
                service.kind = service.kind.max(usage.kind);
                if usage.name < service.name {
                    service.name.clone_from(&usage.name);
                }
                links.entry(from).or_default().push(Reference {
                    source: file,
                    target: None,
                    line: usage.line,
                });
            }
        }
        let mut services: Vec<_> = by_service.into_values().collect();
        for (service, links) in &mut services {
            for refs in links.values_mut() {
                refs.sort_unstable();
                refs.dedup();
                service.files += refs.chunk_by(|a, b| a.source == b.source).count();
            }
        }
        services.sort_by(|a, b| b.0.files.cmp(&a.0.files).then(a.0.key.cmp(&b.0.key)));
        let pinned = view
            .pinned_service
            .as_ref()
            .and_then(|key| services.iter().position(|(service, _)| &service.key == key));
        let ordinary = SERVICE_BUDGET - usize::from(pinned.is_some_and(|id| id >= SERVICE_BUDGET));
        view.services.clear();
        for (id, (service, links)) in services.into_iter().enumerate() {
            if id < ordinary || Some(id) == pinned {
                let to = view.nodes.len();
                view.nodes.push(Node {
                    scope: Scope {
                        name: service.name.clone(),
                        directory: PathBuf::new(),
                        members: Vec::new(),
                    },
                    kind: Kind::External(id),
                    parent: None,
                    children: 0..0,
                    summary: external::label(service.kind).into(),
                    fallback: quantity(service.files, "connected file", "connected files"),
                    file: None,
                });
                view.edges
                    .extend(links.into_iter().map(|(from, references)| Edge {
                        from,
                        to,
                        references,
                    }));
            }
            view.services.push(service);
        }
    }

    fn directory_entries(&self, scope: &Scope) -> Vec<(PathBuf, Vec<usize>)> {
        let mut groups: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
        for &file in &scope.members {
            let path = &self.files[file].path;
            if let Ok(relative) = path.strip_prefix(&scope.directory)
                && let Some(part) = relative.components().next()
            {
                groups
                    .entry(scope.directory.join(part))
                    .or_default()
                    .push(file);
            }
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups
            .sort_by(|(a, a_files), (b, b_files)| b_files.len().cmp(&a_files.len()).then(a.cmp(b)));
        groups
    }

    fn entry_node(&self, path: PathBuf, members: Vec<usize>, parent: Option<usize>) -> Node {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let kind = if self.files[members[0]].path == path {
            Kind::File(members[0])
        } else {
            Kind::Folder
        };
        self.node(
            Scope {
                name,
                directory: path,
                members,
            },
            kind,
            parent,
        )
    }

    fn connections(&self, owners: &HashMap<usize, usize>) -> Vec<Edge> {
        let mut connections = BTreeMap::<_, Vec<_>>::new();
        for (&source, &from) in owners {
            for &Dependency { target, line } in &self.files[source].imports {
                if let Some(&to) = owners.get(&target)
                    && from != to
                {
                    connections.entry((from, to)).or_default().push(Reference {
                        source,
                        target: Some(target),
                        line,
                    });
                }
            }
        }
        connections
            .into_iter()
            .map(|((from, to), mut references)| {
                references.sort_unstable();
                Edge {
                    from,
                    to,
                    references,
                }
            })
            .collect()
    }

    fn node(&self, scope: Scope, kind: Kind, parent: Option<usize>) -> Node {
        let (summary, fallback, file) = match kind {
            Kind::File(id) => {
                let file = &self.files[id];
                let lines = file.card.lines.map_or_else(
                    || "Line count unavailable".into(),
                    |lines| quantity(lines, "line", "lines"),
                );
                let fallback = format!(
                    "{lines} · {}",
                    quantity(file.imports.len(), "import", "imports")
                );
                (file.summary.clone(), fallback, Some(file.card.clone()))
            }
            Kind::Folder => (
                self.folder_summary(&scope.directory),
                quantity(scope.members.len(), "source file", "source files"),
                None,
            ),
            Kind::External(_) => unreachable!("external nodes are attached after local nodes"),
        };
        Node {
            scope,
            kind,
            parent,
            children: 0..0,
            summary,
            fallback,
            file,
        }
    }

    fn folder_summary(&self, folder: &Path) -> String {
        for name in [
            "README.md",
            "mod.rs",
            "lib.rs",
            "index.ts",
            "index.js",
            "__init__.py",
        ] {
            let Ok(source) = read_source(&self.root, &folder.join(name)) else {
                continue;
            };
            let summary = if name == "README.md" {
                source
                    .lines()
                    .map(str::trim)
                    .find(|line| {
                        line.chars().next().is_some_and(char::is_alphabetic)
                            && !line.starts_with("<!--")
                    })
                    .map(short_summary)
            } else {
                header_summary(&source)
            };
            if let Some(summary) = summary {
                return summary;
            }
        }
        String::new()
    }

    pub fn targets(&self, node: &Node) -> Vec<&Path> {
        let members: BTreeSet<_> = node.scope.members.iter().copied().collect();
        let targets: BTreeSet<_> = members
            .iter()
            .flat_map(|&id| self.files[id].imports.iter().map(|import| import.target))
            .filter(|id| !members.contains(id))
            .collect();
        targets
            .into_iter()
            .map(|id| self.files[id].path.as_path())
            .collect()
    }

    pub fn file_path(&self, id: usize) -> &Path {
        &self.files[id].path
    }

    pub fn file_paths(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|file| file.path.as_path())
    }

    pub fn services_of(&self, file: usize) -> &[ServiceUse] {
        &self.files[file].services
    }

    pub fn explanation(&self, file: usize) -> &str {
        self.summaries
            .get(&file)
            .map_or(self.files[file].summary.as_str(), |summary| &summary.detail)
    }

    pub fn match_changed_paths(&self, paths: &[PathBuf]) -> ChangedFiles {
        let mut changed = ChangedFiles::default();
        for path in paths {
            if let Some(relative) = path
                .strip_prefix(&self.root)
                .ok()
                .map(Path::to_path_buf)
                .or_else(|| {
                    path.canonicalize()
                        .ok()?
                        .strip_prefix(&self.root)
                        .ok()
                        .map(Path::to_path_buf)
                })
            {
                if let Ok(file) = self.files.binary_search_by(|file| file.path.cmp(&relative)) {
                    changed.files.insert(file);
                }
                // A deleted or unsupported file can still affect its folder.
                changed
                    .directories
                    .extend(relative.ancestors().skip(1).map(Path::to_path_buf));
            }
        }
        changed
    }

    pub fn file_summary(&self, node: &Node) -> Option<&FileSummary> {
        match node.kind {
            Kind::File(id) => self.summaries.get(&id),
            _ => None,
        }
    }

    pub fn data_objects(&self, node: &Node) -> &[crate::inkling::DataObject] {
        self.file_summary(node)
            .and_then(|summary| summary.data_objects.as_deref())
            .unwrap_or_default()
    }

    pub fn apply_summary(
        &mut self,
        id: usize,
        summary: Option<FileSummary>,
        detected: Option<Vec<ServiceUse>>,
    ) -> bool {
        let services = detected.or_else(|| summary.as_ref()?.services.clone());
        if let Some(summary) = summary {
            self.summaries.insert(id, summary);
        } else {
            self.summaries.remove(&id);
        }
        if let Some(services) = services
            && services != self.files[id].services
        {
            self.files[id].services = services;
            return true;
        }
        false
    }

    pub fn reference_label(&self, reference: Reference, service: &str) -> String {
        let source = self.file_path(reference.source).display();
        match reference.target {
            Some(target) => format!(
                "{source}:{} → {}",
                reference.line,
                self.file_path(target).display()
            ),
            None => format!("{source}:{} → {service}", reference.line),
        }
    }

    /// Reads the imports of `files` again, as after an edit. Returns true if
    /// any file now imports something different.
    pub fn refresh_imports(&mut self, files: &[usize]) -> bool {
        let index = self
            .files
            .iter()
            .enumerate()
            .map(|(id, file)| (file.path.clone(), id))
            .collect();
        let mut changed = false;
        for &id in files {
            let Some(path) = self.files.get(id).map(|file| file.path.clone()) else {
                continue;
            };
            // An unreadable file keeps the imports it had.
            let Ok(source) = read_source(&self.root, &path) else {
                continue;
            };
            let mut imports = imports::dependencies(&path, &source, &index);
            imports.retain(|import| import.target != id);
            if self.files[id].imports != imports {
                self.files[id].imports = imports;
                changed = true;
            }
        }
        changed
    }

    /// What a file does, in a few words: the model's description if there is
    /// one, otherwise the comment at the top of the file.
    pub fn brief(&self, file: usize) -> Option<&str> {
        self.summaries
            .get(&file)
            .map(|summary| summary.brief.as_str())
            .or_else(|| self.files.get(file).map(|file| file.summary.as_str()))
            .filter(|brief| !brief.is_empty())
    }

    pub fn source(&self, id: usize) -> io::Result<String> {
        read_source(&self.root, &self.files[id].path)
    }
}

impl View {
    pub fn changed(&self, node: usize, changes: &ChangedFiles) -> bool {
        let node = &self.nodes[node];
        match node.kind {
            Kind::File(file) => changes.files.contains(&file),
            Kind::Folder => changes.directories.contains(&node.scope.directory),
            Kind::External(_) => false,
        }
    }
    pub fn service(&self, node: usize) -> Option<&Service> {
        match self.nodes[node].kind {
            Kind::External(id) => self.services.get(id),
            _ => None,
        }
    }

    pub fn service_node(&self, key: &str) -> Option<usize> {
        (self.external_node_start..self.nodes.len())
            .find(|&node| self.service(node).is_some_and(|service| service.key == key))
    }

    pub fn is_bundle(&self, edge: usize) -> bool {
        (self.bundle_start..self.external_edge_start).contains(&edge)
    }

    pub fn edge_count(&self, edge: usize) -> String {
        let count = self.edges[edge].count();
        if edge >= self.external_edge_start {
            quantity(count, "service reference", "service references")
        } else {
            quantity(count, "import", "imports")
        }
    }
    pub fn node_label(&self, id: usize) -> String {
        let node = &self.nodes[id];
        match node.parent {
            Some(parent) => format!("{}/{}", self.nodes[parent].scope.name, node.scope.name),
            None => node.scope.name.clone(),
        }
    }

    pub fn edge_caption(&self, id: usize) -> String {
        let edge = &self.edges[id];
        format!(
            "{} → {}",
            self.node_label(edge.from),
            self.node_label(edge.to)
        )
    }
}

fn owners(nodes: &[Node]) -> HashMap<usize, usize> {
    nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| node.children.is_empty())
        .flat_map(|(id, node)| node.scope.members.iter().map(move |&file| (file, id)))
        .collect()
}

pub(super) fn quantity(count: usize, single: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { single } else { plural })
}

fn is_source(path: &Path) -> bool {
    !path
        .components()
        .any(|part| ignored(part.as_os_str().to_str().unwrap_or_default()))
        && matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some(
                "rs" | "js"
                    | "jsx"
                    | "ts"
                    | "tsx"
                    | "mjs"
                    | "cjs"
                    | "mts"
                    | "cts"
                    | "py"
                    | "kt"
                    | "kts"
                    | "java"
                    | "swift"
                    | "go"
                    | "c"
                    | "cpp"
                    | "h"
                    | "hpp"
                    | "cs"
                    | "rb"
                    | "php"
                    | "sh"
                    | "sql"
                    | "vue"
                    | "svelte"
            )
        )
}

fn ignored(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "node_modules"
                | "target"
                | "dist"
                | "build"
                | "vendor"
                | "__pycache__"
                | "coverage"
                | "DerivedData"
        )
}

fn collect_files(root: &Path, folder: &Path, paths: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(root.join(folder))?.flatten() {
        if paths.len() > MAX_FILES || folder.components().count() >= 32 {
            break;
        }
        if ignored(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let path = folder.join(entry.file_name());
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            let _ = collect_files(root, &path, paths);
        } else if file_type.is_file() && is_source(&path) {
            paths.push(path);
        }
    }
    Ok(())
}

pub(super) fn open_source(root: &Path, path: &Path) -> io::Result<File> {
    let path = root.join(path);
    if !fs::symlink_metadata(&path)?.is_file() || !path.canonicalize()?.starts_with(root) {
        return Err(io::Error::other(
            "The path does not point to a regular file inside this project.",
        ));
    }
    File::open(path)
}

fn scan_content(root: &Path, path: &Path) -> io::Result<(Vec<u8>, usize, bool)> {
    let mut file = open_source(root, path)?;
    let mut prefix = Vec::new();
    file.by_ref()
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut prefix)?;
    let complete = prefix.len() as u64 <= MAX_FILE_BYTES;
    let mut lines = prefix.iter().filter(|&&byte| byte == b'\n').count();
    let mut last = prefix.last().copied();
    if !complete {
        // Import parsing is bounded, while counting lines uses a fixed-size buffer.
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            let chunk = &buffer[..count];
            lines += chunk.iter().filter(|&&byte| byte == b'\n').count();
            last = chunk.last().copied();
        }
    }
    lines += usize::from(last.is_some_and(|byte| byte != b'\n'));
    Ok((prefix, lines, complete))
}

pub(super) fn read_source(root: &Path, path: &Path) -> io::Result<String> {
    let mut contents = String::new();
    open_source(root, path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut contents)?;
    if contents.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::other(
            "The file exceeds the 256 KB source limit.",
        ));
    }
    Ok(contents)
}

fn header_summary(source: &str) -> Option<String> {
    source.lines().take(10).map(str::trim).find_map(|line| {
        ["//!", "///", "//", "/*", "*", "# "]
            .iter()
            .find_map(|marker| {
                let comment = line
                    .strip_prefix(marker)?
                    .trim()
                    .trim_end_matches("*/")
                    .trim();
                let first = comment.chars().next()?;
                (first.is_alphabetic()
                    && !["copyright", "license", "spdx", "eslint", "prettier"]
                        .iter()
                        .any(|word| comment.to_ascii_lowercase().starts_with(word)))
                .then(|| short_summary(comment))
            })
    })
}

fn short_summary(text: &str) -> String {
    let Some((end, next)) = text.char_indices().nth(180) else {
        return text.to_owned();
    };
    let prefix = &text[..end];
    let preview = if next.is_whitespace() {
        prefix
    } else {
        prefix
            .rsplit_once(char::is_whitespace)
            .map_or(prefix, |(words, _)| words)
    };
    preview.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camux_github_is_an_external_node_with_its_cli_reference() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let project = Project::scan(root, false).unwrap();
        let view = project.overview();
        let github = view
            .service_node("github")
            .expect("GitHub CLI should produce a GitHub node");
        assert_eq!(
            view.service(github).unwrap().kind,
            ServiceKind::SourceControl
        );
        assert!(view.edges[view.external_edge_start..].iter().any(|edge| {
            edge.to == github
                && edge.references.iter().any(|entry| {
                    entry.target.is_none()
                        && entry.line > 0
                        && project.file_path(entry.source) == Path::new("src/github/cli.rs")
                })
        }));
    }

    #[test]
    fn a_deleted_changed_path_still_highlights_its_section() {
        let root = std::env::temp_dir().join(format!("camux-map-changes-{}", std::process::id()));
        fs::create_dir_all(root.join("services/session")).unwrap();
        fs::write(root.join("services/session/active.ts"), "export {};").unwrap();
        fs::write(root.join("services/session/unchanged.ts"), "export {};").unwrap();
        let project = Project::scan(&root, false).unwrap();
        let overview = project.overview();
        let scope = project.view(overview.nodes[0].scope.clone());
        let changed = project.match_changed_paths(&[
            project.root.join("services/session/deleted.ts"),
            project.root.join("services/session/active.ts"),
        ]);
        let index = |name| {
            scope
                .nodes
                .iter()
                .position(|node| node.scope.name == name)
                .unwrap()
        };
        assert!(scope.changed(index("session"), &changed));
        assert!(scope.changed(index("active.ts"), &changed));
        assert!(!scope.changed(index("unchanged.ts"), &changed));
        let deleted =
            project.match_changed_paths(&[project.root.join("services/session/deleted.ts")]);
        assert!(scope.changed(index("session"), &deleted));
        assert!(!scope.changed(index("active.ts"), &deleted));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_cards_count_lines_past_the_source_preview_limit() {
        let temp = std::env::temp_dir().join(format!("camux-file-card-{}", std::process::id()));
        fs::create_dir(&temp).unwrap();
        let line = "const value = \"abcdefghijklmnopqrstuvwxyz0123456789\";\n";
        let count = MAX_FILE_BYTES as usize / line.len() + 11;
        let source = format!("{}const end = true;", line.repeat(count));
        fs::write(temp.join("big.ts"), &source).unwrap();
        let project = Project::scan(&temp, false).unwrap();
        let overview = project.overview();
        let card = overview.nodes[0].file.as_ref().unwrap();
        assert_eq!(card.lines, Some(source.lines().count()));
        assert!(card.updated.is_some());
        assert!(!card.preview.is_empty());
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn camux_src_connects_code_map_and_workspace_with_the_importing_line() {
        let project = Project::scan(Path::new(env!("CARGO_MANIFEST_DIR")), false).unwrap();
        let overview = project.overview();
        let src = overview
            .nodes
            .iter()
            .find(|node| node.scope.name == "src")
            .unwrap();
        let view = project.view(src.scope.clone());
        let overview_entries: Vec<_> = overview.nodes[src.children.clone()]
            .iter()
            .map(|node| &node.scope.directory)
            .collect();
        let entered_entries: Vec<_> = view.nodes[..view.group_count]
            .iter()
            .map(|node| &node.scope.directory)
            .collect();
        assert_eq!(overview_entries, entered_entries);
        // Give both folders room to preview the importing files, regardless
        // of how many other source folders share the normal preview budget.
        let mut scope = src.scope.clone();
        scope.members.retain(|&id| {
            let path = project.file_path(id);
            path.starts_with("src/code_map") || path.starts_with("src/workspace")
        });
        let view = project.view(scope);
        let node = |path| {
            view.nodes
                .iter()
                .position(|node| node.scope.directory == Path::new(path))
                .unwrap()
        };
        let code_map = node("src/code_map/mod.rs");
        let workspace = node("src/workspace/mod.rs");
        assert_eq!(view.nodes[code_map].parent, Some(node("src/code_map")));
        assert_eq!(view.nodes[workspace].parent, Some(node("src/workspace")));
        let edge = view
            .edges
            .iter()
            .find(|edge| edge.from == code_map && edge.to == workspace)
            .unwrap();
        let bundled = view.edges[view.bundle_start..]
            .iter()
            .find(|edge| edge.from == node("src/code_map") && edge.to == node("src/workspace"))
            .unwrap();
        assert!(
            edge.references
                .iter()
                .all(|entry| bundled.references.contains(entry))
        );
        let import = edge
            .references
            .iter()
            .find(|entry| {
                project.file_path(entry.source) == Path::new("src/code_map/mod.rs")
                    && project.file_path(entry.target.unwrap()) == Path::new("src/workspace/mod.rs")
            })
            .unwrap();
        let source = project.source(import.source).unwrap();
        assert_eq!(
            source.lines().nth(import.line - 1),
            Some("use crate::workspace::Workspace;")
        );
    }

    #[test]
    fn browsing_large_folders_keeps_all_real_entries_reachable() {
        let count = PAGE_SIZE + 5;
        let files: Vec<_> = (0..count)
            .map(|id| SourceFile {
                path: PathBuf::from(format!("src/module{id:02}/index.ts")),
                summary: String::new(),
                card: FileCard::default(),
                services: Vec::new(),
                imports: (id == 0)
                    .then_some(Dependency { target: 1, line: 2 })
                    .into_iter()
                    .collect(),
            })
            .collect();
        let project = Project {
            root: "/test/project".into(),
            files,
            summaries: HashMap::new(),
            limited: false,
        };
        let overview = project.overview();
        let src = &overview.nodes[0];
        let first = project.view(src.scope.clone());
        let second = project.view_page(src.scope.clone(), 1);
        let names = |view: &View, ids: Range<usize>| {
            ids.map(|id| view.nodes[id].scope.name.clone())
                .collect::<Vec<_>>()
        };

        assert_eq!(first.pages, 2);
        assert_eq!(
            names(&overview, src.children.clone()),
            names(&first, 0..first.group_count)
        );
        let visible = [
            names(&first, 0..first.group_count),
            names(&second, 0..second.group_count),
        ]
        .concat();
        assert_eq!(
            visible,
            (0..count)
                .map(|id| format!("module{id:02}"))
                .collect::<Vec<_>>()
        );

        let link = &first.edges[0];
        assert_eq!(first.node_label(link.from), "module00/index.ts");
        assert_eq!(first.node_label(link.to), "module01/index.ts");
    }
}
