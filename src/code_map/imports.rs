use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

type FileIndex = HashMap<PathBuf, usize>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Dependency {
    pub target: usize,
    pub line: usize,
}

pub(super) fn dependencies(file: &Path, source: &str, index: &FileIndex) -> Vec<Dependency> {
    let mut targets = match file.extension().and_then(|ext| ext.to_str()) {
        Some("rs") => rust_dependencies(file, source, index),
        Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts") => {
            js_dependencies(file, source, index)
        }
        _ => Vec::new(),
    };
    targets.sort_unstable();
    targets.dedup_by_key(|dependency| dependency.target);
    targets
}

fn rust_dependencies(file: &Path, source: &str, index: &FileIndex) -> Vec<Dependency> {
    let Ok(parsed) = syn::parse_file(source) else {
        return Vec::new();
    };
    let parent = file.parent().unwrap_or(Path::new(""));
    // A nested module file owns a sibling directory named after its stem.
    let crate_root = parent
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "src"))
        .unwrap_or(Path::new(""));
    let explicit_root = file
        .file_name()
        .is_some_and(|name| name == "lib.rs" || name == "main.rs" || name == "mod.rs");
    let module = if explicit_root || parent == crate_root.join("bin") {
        parent.to_path_buf()
    } else {
        parent.join(file.file_stem().unwrap_or_default())
    };
    let mut targets = Vec::new();
    rust_items(&parsed.items, &module, crate_root, index, &mut targets);
    targets
}

fn rust_items(
    items: &[syn::Item],
    module: &Path,
    crate_root: &Path,
    index: &FileIndex,
    targets: &mut Vec<Dependency>,
) {
    for item in items {
        match item {
            syn::Item::Mod(declaration) => {
                let child = module.join(declaration.ident.to_string());
                if let Some((_, items)) = &declaration.content {
                    rust_items(items, &child, crate_root, index, targets);
                } else if let Some(id) = rust_module(&child, index) {
                    targets.push(Dependency {
                        target: id,
                        line: declaration.mod_token.span.start().line,
                    });
                }
            }
            syn::Item::Use(import) => {
                rust_use(&import.tree, &mut Vec::new(), &mut |segments| {
                    let (mut base, mut remaining) = match segments {
                        [root, rest @ ..] if root == "crate" => (crate_root, rest),
                        [root, rest @ ..] if root == "self" => (module, rest),
                        [root, ..] if root == "super" => (module, segments),
                        _ => (module, segments),
                    };
                    while let [first, rest @ ..] = remaining {
                        if first != "super" {
                            break;
                        }
                        base = base.parent().unwrap_or(Path::new(""));
                        remaining = rest;
                    }
                    let mut target = remaining.iter().fold(base.to_path_buf(), |mut path, name| {
                        if name != "self" {
                            path.push(name);
                        }
                        path
                    });
                    while target != base && target.starts_with(base) {
                        if let Some(id) = rust_module(&target, index) {
                            targets.push(Dependency {
                                target: id,
                                line: import.use_token.span.start().line,
                            });
                            break;
                        }
                        target.pop();
                    }
                });
            }
            _ => {}
        }
    }
}

fn rust_use(tree: &syn::UseTree, parts: &mut Vec<String>, visit: &mut impl FnMut(&[String])) {
    match tree {
        syn::UseTree::Path(path) => {
            parts.push(path.ident.to_string());
            rust_use(&path.tree, parts, visit);
            parts.pop();
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                rust_use(item, parts, visit);
            }
        }
        syn::UseTree::Name(name) => {
            parts.push(name.ident.to_string());
            visit(parts);
            parts.pop();
        }
        syn::UseTree::Rename(rename) => {
            parts.push(rename.ident.to_string());
            visit(parts);
            parts.pop();
        }
        syn::UseTree::Glob(_) => visit(parts),
    }
}

fn rust_module(path: &Path, index: &FileIndex) -> Option<usize> {
    index
        .get(&path.with_extension("rs"))
        .or_else(|| index.get(&path.join("mod.rs")))
        .copied()
}

#[derive(Clone, Copy)]
enum Token<'a> {
    Word(&'a str),
    String(&'a str, usize),
    Punctuation(u8),
}

fn js_dependencies(file: &Path, source: &str, index: &FileIndex) -> Vec<Dependency> {
    let tokens = js_tokens(source);
    let line_ends: Vec<_> = source
        .match_indices('\n')
        .map(|(offset, _)| offset)
        .collect();
    tokens
        .iter()
        .enumerate()
        .filter_map(|(i, token)| {
            let (specifier, offset) = match (token, tokens.get(i + 1), tokens.get(i + 2)) {
                (Token::Word("from"), Some(Token::String(value, offset)), _) => (value, offset),
                (Token::Word("import"), Some(Token::String(value, offset)), _) => (value, offset),
                (
                    Token::Word("require" | "import"),
                    Some(Token::Punctuation(b'(')),
                    Some(Token::String(value, offset)),
                ) => (value, offset),
                _ => return None,
            };
            if !(specifier.starts_with("./") || specifier.starts_with("../")) {
                return None;
            }
            let path = normalize(&file.parent()?.join(specifier))?;
            let target = js_module(&path, index)?;
            let line = line_ends.partition_point(|end| end < offset) + 1;
            Some(Dependency { target, line })
        })
        .collect()
}

fn js_module(path: &Path, index: &FileIndex) -> Option<usize> {
    if let Some(id) = index.get(path) {
        return Some(*id);
    }
    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        let replacements = match extension {
            "js" | "jsx" => &["ts", "tsx"][..],
            "mjs" => &["mts"][..],
            "cjs" => &["cts"][..],
            _ => &[][..],
        };
        return replacements
            .iter()
            .find_map(|ext| index.get(&path.with_extension(ext)).copied());
    }
    ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"]
        .iter()
        .find_map(|ext| {
            index
                .get(&path.with_extension(ext))
                .or_else(|| index.get(&path.join("index").with_extension(ext)))
                .copied()
        })
}

fn normalize(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir if normalized.pop() => {}
            _ => return None,
        }
    }
    Some(normalized)
}

fn js_tokens(source: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let bytes = source.as_bytes();
    let mut cursor = 0;
    while let Some(&byte) = bytes.get(cursor) {
        let start = cursor;
        cursor += 1;
        match byte {
            byte if byte.is_ascii_whitespace() => {}
            b'/' if bytes.get(cursor) == Some(&b'/') => {
                while bytes.get(cursor).is_some_and(|&byte| byte != b'\n') {
                    cursor += 1;
                }
            }
            b'/' if bytes.get(cursor) == Some(&b'*') => {
                cursor = source
                    .get(cursor + 1..)
                    .and_then(|tail| tail.find("*/"))
                    .map_or(bytes.len(), |end| cursor + 1 + end + 2);
            }
            quote @ (b'\'' | b'"' | b'`') => {
                let content = cursor;
                while let Some(&byte) = bytes.get(cursor) {
                    cursor += 1;
                    if byte == quote {
                        if quote != b'`' {
                            tokens.push(Token::String(&source[content..cursor - 1], start));
                        }
                        break;
                    }
                    if byte == b'\\' {
                        cursor = (cursor + 1).min(bytes.len());
                    }
                }
            }
            byte if is_identifier_byte(byte) => {
                while bytes
                    .get(cursor)
                    .is_some_and(|&byte| is_identifier_byte(byte))
                {
                    cursor += 1;
                }
                tokens.push(Token::Word(&source[start..cursor]));
            }
            _ => tokens.push(Token::Punctuation(byte)),
        }
    }
    tokens
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_local_javascript_imports_without_reading_comments_or_external_packages() {
        let index = HashMap::from([
            (PathBuf::from("app/lib.ts"), 1),
            (PathBuf::from("app/ui/index.js"), 2),
            (PathBuf::from("app/unused.js"), 3),
            (PathBuf::from("external.js"), 4),
        ]);
        let source = r#"
            // import './unused.js'
            /* require('./unused.js') */
            import { foo } from
                './lib.js';
            export { view } from './ui';
            void import('./ui/index.js');
            require('external');
        "#;
        assert_eq!(
            dependencies(Path::new("app/main.ts"), source, &index),
            [
                Dependency { target: 1, line: 5 },
                Dependency { target: 2, line: 6 }
            ]
        );
    }

    #[test]
    fn resolves_rust_modules_and_grouped_imports() {
        let index = HashMap::from([
            (PathBuf::from("src/app/view.rs"), 1),
            (PathBuf::from("src/app/helpers/mod.rs"), 2),
            (PathBuf::from("src/shared.rs"), 3),
        ]);
        let source = "mod view;\nuse self::helpers as tools;\nuse crate::{shared::name, missing};";
        assert_eq!(
            dependencies(Path::new("src/app/mod.rs"), source, &index),
            [
                Dependency { target: 1, line: 1 },
                Dependency { target: 2, line: 2 },
                Dependency { target: 3, line: 3 }
            ]
        );
    }
}
