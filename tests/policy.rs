//! docs/contracts.md is generated, and every checked clause names a real test.
use brain::policy::{self, Status};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const DOCUMENT: &str = "docs/contracts.md";
const BLESS: &str = "BRAIN_BLESS=1 cargo test --test policy";

#[test]
fn the_document_matches_the_policy() {
    let expected = policy::render_markdown();
    assert!(
        expected.contains(BLESS),
        "the document must name its command"
    );
    if std::env::var_os("BRAIN_BLESS").is_some() {
        fs::write(DOCUMENT, &expected).unwrap();
    }
    let found = fs::read_to_string(DOCUMENT).unwrap_or_default();
    // Both texts are long. Name the first line that differs instead.
    let mut lines = expected.lines().zip(found.lines());
    let line = lines.position(|(new, old)| new != old);
    assert!(
        found == expected,
        "{DOCUMENT} is out of date (first differing line: {:?}). Run: {BLESS}",
        line.map(|n| n + 1)
    );
}

#[test]
fn the_command_prints_the_same_clauses() {
    let output = Command::new(env!("CARGO_BIN_EXE_brain"))
        .arg("--policy")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let printed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed, policy::json());
}

fn files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, found);
        } else if path
            .extension()
            .is_some_and(|e| ["rs", "mjs", "tla"].iter().any(|known| e == *known))
        {
            found.push(path);
        }
    }
}

/// IDs in `// policy: a, b` comments. A line in TLA+ starts with `\*` instead.
fn markers() -> Vec<(PathBuf, String)> {
    let mut paths = Vec::new();
    for dir in ["src", "tests", "formal"] {
        files(Path::new(dir), &mut paths);
    }
    let mut found = Vec::new();
    for path in paths {
        let text = fs::read_to_string(&path).unwrap();
        // Outside its test module a source file proves nothing.
        let tests = if path.starts_with("src") && !path.ends_with("tests.rs") {
            text.split_once("#[cfg(test)]").map_or("", |(_, t)| t)
        } else {
            &text
        };
        for line in tests.lines().map(str::trim) {
            let comment = line.strip_prefix("//").or(line.strip_prefix(r"\*"));
            if let Some(ids) = comment.and_then(|c| c.trim_start().strip_prefix("policy: ")) {
                found.extend(ids.split(", ").map(|id| (path.clone(), id.to_owned())));
            }
        }
    }
    found
}

#[test]
fn every_checked_clause_names_a_test_and_every_marker_a_clause() {
    let clauses = policy::clauses();
    let ids: HashSet<_> = clauses.iter().map(|c| c.id).collect();
    assert_eq!(ids.len(), clauses.len(), "duplicate clause ID");
    let markers = markers();
    let unknown: Vec<_> = markers
        .iter()
        .filter(|(_, id)| !ids.contains(id.as_str()))
        .collect();
    assert!(unknown.is_empty(), "markers without a clause: {unknown:#?}");
    let marked: HashSet<_> = markers.iter().map(|(_, id)| id.as_str()).collect();
    let missing: Vec<_> = clauses
        .iter()
        .filter(|c| c.status == Status::Checked && !marked.contains(c.id))
        .map(|c| c.id)
        .collect();
    assert!(
        missing.is_empty(),
        "no test is marked `policy: <id>` for {missing:#?}"
    );
}

/// These cannot import the constants.
// policy: wait.client
#[test]
fn copies_outside_rust_match_the_policy() {
    let pi = policy::PI_TIMEOUT.as_millis();
    let output = policy::HOOK_OUTPUT_LIMIT;
    let files = policy::count(policy::MAX_FILES);
    let life = policy::span(policy::NOTE_LIFETIME);
    // Twice the larger limit, so that Brain itself decides what was shortened.
    let sent = 2 * policy::REQUEST_LIMIT.max(policy::REPLY_LIMIT);
    let request = policy::bytes(policy::REQUEST_LIMIT as u64);
    let reply = policy::bytes(policy::REPLY_LIMIT as u64);
    let log = policy::bytes(policy::LOG_LIMIT as u64);
    let history = policy::bytes(policy::HISTORY_LIMIT as u64);
    let digest = policy::bytes(policy::TURN_DIGEST_LIMIT as u64);
    let read = policy::bytes(policy::TIMELINE_LIMIT as u64);
    let fields = format!(
        "goal {}, progress {}, next {}, evidence {}.",
        policy::GOAL_LIMIT,
        policy::PROGRESS_LIMIT,
        policy::NEXT_LIMIT,
        policy::EVIDENCE_LIMIT
    );
    for (path, text) in [
        ("integrations/pi/brain-brief.ts", format!("timeout: {pi}, ")),
        (
            "integrations/pi/brain-brief.ts",
            format!("Buffer.byteLength(stdout) > {output})"),
        ),
        (
            "integrations/pi/brain-brief.ts",
            format!("text.slice(0, {sent})"),
        ),
        (
            "integrations/pi/brain-brief.ts",
            format!("Brain's {request} request limit"),
        ),
        ("brain.usage.kdl", format!("repeat up to {files} times")),
        (
            "skills/brain-checkpoint/SKILL.md",
            format!("up to {files} relevant"),
        ),
        (
            "skills/brain-checkpoint/SKILL.md",
            format!("Limits in characters: {fields}"),
        ),
        ("README.md", format!("expire after {life}")),
        (
            "README.md",
            format!("up to {} bytes", policy::COMMAND_LIMIT),
        ),
        (
            "README.md",
            format!(
                "about {} per session",
                policy::bytes(policy::TRAIL_LIMIT as u64)
            ),
        ),
        (
            "README.md",
            format!("keeps up to {request} of a request and {reply} of a reply"),
        ),
        ("README.md", format!("latest turns of a task, up to {log}.")),
        ("README.md", format!("each with up to {digest} about")),
        ("README.md", format!("about {history} per task")),
        ("README.md", format!("more than {read} becomes")),
        ("docs/setup.md", format!("up to about {history}.")),
    ] {
        assert!(
            fs::read_to_string(path).unwrap().contains(&text),
            "{path} must say {text:?}"
        );
    }
}
