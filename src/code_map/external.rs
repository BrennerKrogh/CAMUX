//! Names and source references for external integrations.

use std::collections::BTreeMap;

use eframe::egui::Color32;

use crate::inkling::{ServiceKind, ServiceUse};
use crate::theme::Palette;

pub(super) fn key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn service_name(name: &str) -> Option<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().count() > 60
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || " -_.".contains(c))
    {
        return None;
    }
    let id = key(&name);
    let name = match id.as_str() {
        "" => return None,
        "github" | "githubcom" | "apigithubcom" | "githubapi" | "githubcli" | "githubrestapi"
        | "githubgraphqlapi" => "GitHub",
        "postgres" | "postgresql" => "PostgreSQL",
        "mongodb" => "MongoDB",
        "redis" => "Redis",
        "amazonwebservicess3" | "amazons3" | "awss3" | "s3" => "Amazon S3",
        "supabase" => "Supabase",
        _ => &name,
    };
    Some(name.to_owned())
}

pub(super) fn code_line(line: &str) -> bool {
    let line = line.trim_start();
    !line.is_empty()
        && !["//", "/*", "*", "#", "-- "]
            .iter()
            .any(|prefix| line.starts_with(prefix))
}

fn explicit(line: &str) -> Option<(&'static str, ServiceKind)> {
    let line = line.trim_start();
    let call = |needle: &str| {
        line.match_indices(needle)
            .any(|(offset, _)| !line[..offset].contains(['\"', '\'']))
    };
    if call("Command::new(gh_executable())")
        || call("Command::new(\"gh\")")
        || ["gh api ", "gh pr ", "gh repo "]
            .iter()
            .any(|prefix| line.starts_with(prefix))
    {
        return Some(("GitHub", ServiceKind::SourceControl));
    }
    for (patterns, name, kind) in [
        (
            &[
                "PgPool::connect",
                "tokio_postgres::connect",
                "psycopg.connect",
            ] as &[_],
            "PostgreSQL",
            ServiceKind::Database,
        ),
        (
            &["MongoClient.connect", "mongodb::Client::with_uri_str"],
            "MongoDB",
            ServiceKind::Database,
        ),
        (
            &["redis::Client::open", "redis.Redis(", "redis.from_url("],
            "Redis",
            ServiceKind::Database,
        ),
        (
            &["boto3.client(\"s3\")", "boto3.client('s3')"],
            "Amazon S3",
            ServiceKind::Storage,
        ),
    ] {
        if patterns.iter().any(|pattern| call(pattern)) {
            return Some((name, kind));
        }
    }
    None
}

pub(super) fn detect(source: &str, candidates: Vec<ServiceUse>) -> Vec<ServiceUse> {
    let lines = source
        .lines()
        .enumerate()
        .filter(|(_, line)| code_line(line));
    let mut found = BTreeMap::<_, ServiceUse>::new();
    let mut add = |name: String, kind: ServiceKind, line| {
        found
            .entry((key(&name), line))
            .and_modify(|service| service.kind = service.kind.max(kind))
            .or_insert(ServiceUse {
                name,
                kind,
                line,
                evidence: String::new(),
            });
    };
    for (i, line) in lines.clone() {
        if let Some((name, kind)) = explicit(line) {
            add(name.into(), kind, i + 1);
        }
    }
    let mut replaced = Vec::new();
    for candidate in candidates.into_iter().take(6) {
        let Some(name) = service_name(&candidate.name) else {
            continue;
        };
        let evidence = candidate.evidence.trim();
        if !(8..=400).contains(&evidence.len())
            || evidence.contains(['\r', '\n'])
            || !code_line(evidence)
        {
            continue;
        }
        if let Some((i, line)) = lines.clone().find(|&(_, line)| line.contains(evidence)) {
            let kind = match name.as_str() {
                "GitHub" => ServiceKind::SourceControl,
                "Amazon S3" => ServiceKind::Storage,
                _ => candidate.kind,
            };
            if matches!(kind, ServiceKind::Database | ServiceKind::Security)
                && let Some((engine, ServiceKind::Database)) = explicit(line)
                && name != engine
            {
                replaced.push((key(engine), i + 1));
            }
            add(name, kind, i + 1);
        }
    }
    for entry in replaced {
        found.remove(&entry);
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_source_backed_model_references_join_explicit_services() {
        let candidate = |name: &str, kind, evidence: &str| ServiceUse {
            name: name.into(),
            kind,
            evidence: evidence.into(),
            line: 99,
        };
        let source = "// Connects to PhantomDatabase\nlet cli = Command::new(\"gh\");\nlet client = PgPool::connect(identity_config);\nlet link = \"https://github.com/example/project\";";
        let services = detect(
            source,
            vec![
                candidate("GitHub CLI", ServiceKind::Api, "Command::new(\"gh\")"),
                candidate(
                    "Identity database",
                    ServiceKind::Security,
                    "PgPool::connect(identity_config)",
                ),
                candidate(
                    "PhantomDatabase",
                    ServiceKind::Database,
                    "Connects to PhantomDatabase",
                ),
                candidate("Unknown API", ServiceKind::Api, "missing_client.connect()"),
            ],
        );
        assert_eq!(services.len(), 2);
        assert_eq!(
            (&*services[0].name, services[0].kind, services[0].line),
            ("GitHub", ServiceKind::SourceControl, 2)
        );
        assert_eq!(
            (&*services[1].name, services[1].kind, services[1].line),
            ("Identity database", ServiceKind::Security, 3)
        );
        assert!(services.iter().all(|service| service.evidence.is_empty()));
    }
}

pub(super) fn label(kind: ServiceKind) -> &'static str {
    match kind {
        ServiceKind::Security => "Security and identity",
        ServiceKind::Database => "Database",
        ServiceKind::SourceControl => "Source control",
        ServiceKind::Storage => "Storage or registry",
        ServiceKind::Messaging => "Messaging",
        ServiceKind::Api => "Remote API",
        ServiceKind::Other => "External service",
    }
}

pub(super) fn color(kind: ServiceKind, palette: Palette) -> Color32 {
    match kind {
        ServiceKind::Security => palette.critical,
        ServiceKind::Database => palette.series[0],
        ServiceKind::SourceControl => palette.series[2],
        ServiceKind::Messaging => palette.series[1],
        ServiceKind::Api => palette.series[3],
        ServiceKind::Storage | ServiceKind::Other => palette.text_secondary,
    }
}
