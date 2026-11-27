use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::format::short_date;

use super::imports::{self, Dependency};

const MAX_FILES: usize = 24_000;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_BOXES: usize = 6;
const MAX_CHILDREN: usize = 4;

pub(super) struct Project {
    pub root: PathBuf,
    files: Vec<SourceFile>,
    pub limited: bool,
}

struct SourceFile {
    path: PathBuf,
    summary: String,
    card: FileCard,
    imports: Vec<Dependency>,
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
    Group,
}

pub(super) struct View {
    pub scope: Scope,
    pub nodes: Vec<Node>,
    pub group_count: usize,
    pub group_edges: Vec<Edge>,
    pub edges: Vec<Edge>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Edge {
    pub from: usize,
    pub to: usize,
    pub imports: Vec<FileImport>,
}

impl Edge {
    pub fn count(&self) -> usize {
        self.imports.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct FileImport {
    pub source: usize,
    pub target: usize,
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
                }
            })
            .collect();
        Ok(Self {
            root,
            files,
            limited,
        })
    }

    pub fn overview(&self) -> View {
        self.view(Scope {
            name: self
                .root
                .file_name()
                .unwrap_or(self.root.as_os_str())
                .to_string_lossy()
                .into_owned(),
            directory: PathBuf::new(),
            members: (0..self.files.len()).collect(),
        })
    }

    pub fn view(&self, scope: Scope) -> View {
        let mut nodes = self.children(&scope, None, MAX_BOXES, &HashMap::new());
        let group_count = nodes.len();
        let group_owners = owners(&nodes);
        let group_edges = self.connections(&group_owners);
        let mut importance = HashMap::new();
        for edge in &group_edges {
            for link in &edge.imports {
                *importance.entry(link.source).or_default() += 1;
                *importance.entry(link.target).or_default() += 1;
            }
        }
        for parent in 0..group_count {
            if nodes[parent].kind == Kind::Folder {
                let children = self.children(
                    &nodes[parent].scope,
                    Some(parent),
                    MAX_CHILDREN,
                    &importance,
                );
                nodes.extend(children);
            }
        }

        // The deepest visible node owns each file, so arrows run between the
        // actual file boxes whenever both endpoints appear in the graph.
        let edges = self.connections(&owners(&nodes));
        View {
            scope,
            nodes,
            group_count,
            group_edges,
            edges,
        }
    }

    fn children(
        &self,
        scope: &Scope,
        parent: Option<usize>,
        limit: usize,
        importance: &HashMap<usize, usize>,
    ) -> Vec<Node> {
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
        let mut groups: Vec<_> = groups
            .into_iter()
            .map(|(path, members)| {
                let weight: usize = members.iter().filter_map(|file| importance.get(file)).sum();
                (path, members, weight)
            })
            .collect();
        groups.sort_by(|(a, a_files, a_weight), (b, b_files, b_weight)| {
            b_weight
                .cmp(a_weight)
                .then(b_files.len().cmp(&a_files.len()))
                .then(a.cmp(b))
        });
        let remaining = (groups.len() > limit).then(|| groups.split_off(limit - 1));
        let mut nodes: Vec<_> = groups
            .into_iter()
            .map(|(path, members, _)| {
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
            })
            .collect();
        if let Some(remaining) = remaining {
            let members = remaining
                .into_iter()
                .flat_map(|(_, members, _)| members)
                .collect();
            nodes.push(self.node(
                Scope {
                    name: "Other modules".into(),
                    directory: scope.directory.clone(),
                    members,
                },
                Kind::Group,
                parent,
            ));
        }
        nodes
    }

    fn connections(&self, owners: &HashMap<usize, usize>) -> Vec<Edge> {
        let mut connections = BTreeMap::<_, Vec<_>>::new();
        for (&source, &from) in owners {
            for &Dependency { target, line } in &self.files[source].imports {
                if let Some(&to) = owners.get(&target)
                    && from != to
                {
                    connections.entry((from, to)).or_default().push(FileImport {
                        source,
                        target,
                        line,
                    });
                }
            }
        }
        connections
            .into_iter()
            .map(|((from, to), mut imports)| {
                imports.sort_unstable();
                Edge { from, to, imports }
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
            Kind::Folder | Kind::Group => {
                let summary = if kind == Kind::Folder {
                    self.folder_summary(&scope.directory)
                } else {
                    String::new()
                };
                (
                    summary,
                    quantity(scope.members.len(), "source file", "source files"),
                    None,
                )
            }
        };
        Node {
            scope,
            kind,
            parent,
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

    pub fn source(&self, id: usize) -> io::Result<String> {
        read_source(&self.root, &self.files[id].path)
    }
}

impl View {
    pub fn node_label(&self, id: usize) -> String {
        let node = &self.nodes[id];
        match node.parent {
            Some(parent) => format!("{}/{}", self.nodes[parent].scope.name, node.scope.name),
            None => node.scope.name.clone(),
        }
    }
}

fn owners(nodes: &[Node]) -> HashMap<usize, usize> {
    nodes
        .iter()
        .enumerate()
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

fn open_source(root: &Path, path: &Path) -> io::Result<File> {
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

fn read_source(root: &Path, path: &Path) -> io::Result<String> {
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
    let clipped: String = text.chars().take(115).collect();
    if clipped.len() < text.len() {
        format!("{}…", clipped.trim_end())
    } else {
        clipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let import = edge
            .imports
            .iter()
            .find(|entry| {
                project.file_path(entry.source) == Path::new("src/code_map/mod.rs")
                    && project.file_path(entry.target) == Path::new("src/workspace/mod.rs")
            })
            .unwrap();
        let source = project.source(import.source).unwrap();
        assert_eq!(
            source.lines().nth(import.line - 1),
            Some("use crate::workspace::Workspace;")
        );
    }

    #[test]
    fn overview_aggregates_cross_module_edges_and_keeps_every_file_reachable() {
        let mut files: Vec<_> = (0..10)
            .map(|id| SourceFile {
                path: PathBuf::from(format!("src/module{id}/index.ts")),
                summary: String::new(),
                card: FileCard {
                    lines: Some(1),
                    ..Default::default()
                },
                imports: Vec::new(),
            })
            .collect();
        files[0].imports = [1, 8, 9]
            .map(|target| Dependency {
                target,
                line: target + 1,
            })
            .to_vec();
        let project = Project {
            root: "/test/project".into(),
            files,
            limited: false,
        };
        let root = project.overview();
        let overview = project.view(root.nodes[0].scope.clone());
        assert_eq!(overview.group_count, MAX_BOXES);
        assert_eq!(
            overview.group_edges,
            [
                Edge {
                    from: 0,
                    to: 1,
                    imports: vec![FileImport {
                        source: 0,
                        target: 1,
                        line: 2
                    }]
                },
                Edge {
                    from: 0,
                    to: 5,
                    imports: vec![
                        FileImport {
                            source: 0,
                            target: 8,
                            line: 9
                        },
                        FileImport {
                            source: 0,
                            target: 9,
                            line: 10
                        }
                    ]
                }
            ]
        );
        let others = &overview.nodes[overview.group_count - 1];
        assert!(others.kind == Kind::Group);
        let expanded = project.view(others.scope.clone());
        let members: BTreeSet<_> = expanded
            .nodes
            .iter()
            .take(expanded.group_count)
            .flat_map(|node| &node.scope.members)
            .copied()
            .collect();
        assert_eq!(members, (5..10).collect());
    }
}
