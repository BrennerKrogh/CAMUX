//! Source references for the in-code data objects found by Inkling.

use crate::inkling::{DataObject, MAX_DATA_OBJECTS};

use super::external::code_line;

pub(super) const VISIBLE_TABS: usize = 3;

pub(super) fn verify(source: &str, candidates: Vec<DataObject>) -> Vec<DataObject> {
    let identifier_char = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut objects = Vec::<DataObject>::new();
    for candidate in candidates.into_iter().take(MAX_DATA_OBJECTS) {
        let name = candidate.name.trim();
        let evidence = candidate.evidence.trim();
        let description = candidate
            .description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if name.is_empty()
            || name.chars().count() > 60
            || !name.chars().all(identifier_char)
            || description.is_empty()
            || evidence == name
            || !evidence
                .split(|c| !identifier_char(c))
                .any(|part| part == name)
        {
            continue;
        }
        let Some(line) = source
            .lines()
            .position(|line| code_line(line) && line.contains(evidence))
        else {
            continue;
        };
        let line = line + 1;
        if !objects
            .iter()
            .any(|object| object.name == name && object.line == line)
        {
            objects.push(DataObject {
                name: name.to_owned(),
                description: description.chars().take(200).collect(),
                line,
                evidence: String::new(),
            });
        }
    }
    objects.sort_by_key(|object| object.line);
    objects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_model_objects_against_real_source_lines() {
        let candidate = |name: &str, evidence: &str| DataObject {
            name: name.into(),
            description: format!("Holds the {name} records."),
            line: 100,
            evidence: evidence.into(),
        };
        let source = "// const fake = new Map();\nconst users = new Map();\nconst roles = {};";
        let objects = verify(
            source,
            vec![
                candidate("roles", "roles = {}"),
                candidate("fake", "const fake = new Map()"),
                candidate("user", "users = new Map()"),
                candidate("users", "users = new Map()"),
                candidate("users", "const users = new Map()"),
            ],
        );
        assert_eq!(
            objects
                .iter()
                .map(|object| (object.name.as_str(), object.line))
                .collect::<Vec<_>>(),
            [("users", 2), ("roles", 3)]
        );
        assert!(objects.iter().all(|object| object.evidence.is_empty()));
    }
}
