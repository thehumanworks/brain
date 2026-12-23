//! Append-only named checkpoints. SQLite layout and digests are shared with Brain 0.3.1.
use crate::{
    policy::{
        EVIDENCE_LIMIT, GOAL_LIMIT, MAX_FILES, NEXT_LIMIT, PROGRESS_LIMIT, SOURCE_AGENT_LIMIT,
        SOURCE_SESSION_LIMIT, TASK_ID_LIMIT,
    },
    project::Project,
};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use rusqlite::{Connection, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{path::PathBuf, sync::LazyLock};

mod files;

/// The caller owns the migration transaction and the journal's schema version.
pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS revisions (
            project TEXT NOT NULL,
            task TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK (revision > 0),
            status TEXT NOT NULL CHECK (status IN ('active', 'blocked', 'done')),
            goal TEXT NOT NULL,
            progress TEXT NOT NULL,
            next_step TEXT,
            evidence TEXT,
            source TEXT,
            recorded_at INTEGER NOT NULL,
            head TEXT,
            files TEXT NOT NULL,
            PRIMARY KEY (project, task, revision),
            CHECK ((status = 'done' AND next_step IS NULL AND evidence IS NOT NULL)
                OR (status != 'done' AND next_step IS NOT NULL))
        ) WITHOUT ROWID;",
    )?;
    // An unversioned SQLite file with an unrelated table named "revisions"
    // must never be upgraded. Check the column layout and compound primary key.
    let mut columns = db.prepare("PRAGMA table_info(revisions)")?;
    let schema = columns
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, i64>(5)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let expected = [
        ("project", 1),
        ("task", 2),
        ("revision", 3),
        ("status", 0),
        ("goal", 0),
        ("progress", 0),
        ("next_step", 0),
        ("evidence", 0),
        ("source", 0),
        ("recorded_at", 0),
        ("head", 0),
        ("files", 0),
    ];
    ensure!(
        schema
            .iter()
            .map(|(name, pk)| (name.as_str(), *pk))
            .eq(expected),
        "unsupported checkpoint schema"
    );
    Ok(())
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Checkpoint {
    pub task: String,
    pub revision: i64,
    pub status: String,
    pub goal: String,
    pub progress: String,
    pub next_step: Option<String>,
    pub evidence: Option<String>,
    pub source: Option<String>,
    pub recorded_at: i64,
    pub head: Option<String>,
    pub files: Vec<String>,
    pub changed_files: Option<Vec<String>>,
    pub head_changed: Option<bool>,
    /// Edited files that the author did not name. The note keeps them. They
    /// never decide what a reader may do.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_from_trail: Option<Evidence>,
    #[serde(skip)]
    traced: Map<String, Value>,
    #[serde(skip)]
    hashes: Map<String, Value>,
}

/// Files a session edited and did not name in this revision, as the note keeps them.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Traced {
    pub revision: i64,
    hashes: Map<String, Value>,
    /// Edited files that did not fit or could not be tracked.
    more: usize,
}

/// What a reader sees of them.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Evidence {
    pub files: Vec<String>,
    /// None until they were checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed: Option<Vec<String>>,
    pub more: usize,
}

impl Traced {
    pub fn at(self, revision: i64) -> Self {
        Self { revision, ..self }
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.hashes.keys()
    }
}

#[derive(Clone, Debug)]
pub struct Save {
    pub task: String,
    pub expect: i64,
    pub status: String,
    pub goal: Option<String>,
    pub progress: String,
    pub next_step: Option<String>,
    pub evidence: Option<String>,
    pub source: Option<String>,
    /// None inherits the previous revision's paths. Every save rehashes them.
    pub files: Option<Vec<PathBuf>>,
}

impl Default for Save {
    fn default() -> Self {
        Self {
            task: String::new(),
            expect: 0,
            status: "active".into(),
            goal: None,
            progress: String::new(),
            next_step: None,
            evidence: None,
            source: None,
            files: None,
        }
    }
}

pub fn valid_task(id: &str) -> bool {
    id.len() <= TASK_ID_LIMIT
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

pub fn valid_source(source: &str) -> bool {
    static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[\pL\pN_.-]+\z").unwrap());
    source.split_once(':').is_some_and(|(agent, session)| {
        agent.chars().count() <= SOURCE_AGENT_LIMIT
            && session.chars().count() <= SOURCE_SESSION_LIMIT
            && PART.is_match(agent)
            && PART.is_match(session)
    })
}

fn printable(text: &str, limit: usize) -> bool {
    // Python str.isprintable() excludes Unicode separators and other nonprinting
    // categories, with an exception for ordinary ASCII space.
    static TEXT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[ \pL\pM\pN\pP\pS]+\z").unwrap());
    text.chars().count() <= limit && TEXT.is_match(text)
}

fn field(label: &str, value: &str, limit: usize) -> Result<String> {
    let text = value
        .split(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    ensure!(
        printable(&text, limit),
        "{label} must be 1–{limit} printable characters"
    );
    Ok(text)
}

fn optional_field(label: &str, value: Option<&str>, limit: usize) -> Result<Option<String>> {
    value.map(|s| field(label, s, limit)).transpose()
}

fn record(row: &Row<'_>) -> Result<Checkpoint> {
    let hashes: Map<String, Value> = serde_json::from_str(&row.get::<_, String>("files")?)?;
    ensure!(hashes.len() <= MAX_FILES, "too many checkpoint files");
    Ok(Checkpoint {
        task: row.get("task")?,
        revision: row.get("revision")?,
        status: row.get("status")?,
        goal: row.get("goal")?,
        progress: row.get("progress")?,
        next_step: row.get("next_step")?,
        evidence: row.get("evidence")?,
        source: row.get("source")?,
        recorded_at: row.get("recorded_at")?,
        head: row.get("head")?,
        files: hashes.keys().cloned().collect(),
        changed_files: None,
        head_changed: None,
        files_from_trail: None,
        traced: Map::new(),
        hashes,
    })
}

impl Checkpoint {
    /// Add the edited files that nobody named, if they belong to this revision.
    pub fn credit(&mut self, traced: Option<&Traced>) {
        if let Some(t) = traced.filter(|t| t.revision == self.revision) {
            self.traced = t.hashes.clone();
            self.files_from_trail = Some(Evidence {
                files: t.names().cloned().collect(),
                changed: None,
                more: t.more,
            });
        }
    }
}

/// Latest revision for each task, including completed ones. No filesystem checks.
pub fn list(db: &Connection, project: &Project) -> Result<Vec<Checkpoint>> {
    let mut statement = db.prepare(
        "SELECT * FROM revisions WHERE project = ?1 AND (task, revision) IN
            (SELECT task, max(revision) FROM revisions WHERE project = ?1 GROUP BY task)
         ORDER BY recorded_at DESC, task",
    )?;
    statement.query_and_then([project.key()], record)?.collect()
}

/// Exact ID, optionally pinned to a historical revision. Call verify before use.
pub fn read(
    db: &Connection,
    project: &Project,
    task: &str,
    revision: Option<i64>,
) -> Result<Option<Checkpoint>> {
    ensure!(
        revision.is_none_or(|r| r > 0),
        "revision must be a positive SQLite integer"
    );
    let mut statement = db.prepare(
        "SELECT * FROM revisions WHERE project = ?1 AND task = ?2
            AND (?3 IS NULL OR revision = ?3) ORDER BY revision DESC LIMIT 1",
    )?;
    let mut rows = statement.query(params![project.key(), task, revision])?;
    rows.next()?.map(record).transpose()
}

/// Every revision of a task, oldest first. No filesystem checks.
pub fn history(db: &Connection, project: &Project, task: &str) -> Result<Vec<Checkpoint>> {
    let mut statement =
        db.prepare("SELECT * FROM revisions WHERE project = ?1 AND task = ?2 ORDER BY revision")?;
    statement
        .query_and_then([project.key(), task], record)?
        .collect()
}

/// Unknown HEAD remains distinct from a match. Unsafe or unreadable files count
/// as changed, including symlinks introduced after the original save.
pub fn verify(saved: &mut Checkpoint, project: &Project) {
    let changed = |hashes: &Map<String, Value>| {
        let differs = |(path, old): &(&String, &Value)| {
            files::fingerprint(&project.top, path).as_ref().ok() != Some(*old)
        };
        let names = hashes.iter().filter(differs).map(|(path, _)| path.clone());
        names.collect::<Vec<_>>()
    };
    saved.changed_files = Some(changed(&saved.hashes));
    if let Some(edited) = &mut saved.files_from_trail {
        edited.changed = Some(changed(&saved.traced));
    }
    let current = project.head();
    saved.head_changed =
        (current.is_some() || saved.head.is_some()).then_some(current != saved.head);
}

/// File and commit evidence for one save.
pub struct Observed {
    hashes: Map<String, Value>,
    head: Option<String>,
}

/// Hash files and ask Git before taking the write lock. Every project shares the
/// journal, so slow reads under that lock would make other sessions' hooks fail.
/// Inherited paths come from the immutable revision that `save` requires.
pub fn observe(db: &Connection, project: &Project, edit: &Save) -> Result<Observed> {
    ensure!(
        Project::discover(&project.cwd)? == *project,
        "project boundary changed"
    );
    let inherited = if edit.files.is_none() && edit.expect > 0 {
        read(db, project, &edit.task, Some(edit.expect))?.map_or_else(Vec::new, |old| old.files)
    } else {
        Vec::new()
    };
    Ok(Observed {
        hashes: files::capture(project, edit.files.as_deref(), inherited)?,
        head: project.head(),
    })
}

/// Hash the edited files that this save does not name, the latest first. `lost`
/// counts those whose names are gone.
pub fn trace(p: &Project, seen: &Observed, edited: &[String], lost: usize) -> Option<Traced> {
    let mut names: Vec<String> = Vec::new();
    for name in edited {
        if !seen.hashes.contains_key(name) && !names.contains(name) {
            names.push(name.clone());
        }
    }
    let (hashes, more) = files::evidence(&p.top, &names);
    (!names.is_empty() || lost > 0).then_some(Traced {
        revision: 0,
        hashes,
        more: more + lost,
    })
}

/// Append under the caller's BEGIN IMMEDIATE, so linked turn checks and the
/// revision guard are committed or rolled back as a unit.
pub fn save(
    tx: &Transaction<'_>,
    project: &Project,
    edit: &Save,
    seen: Observed,
    now_ms: i64,
) -> Result<Checkpoint> {
    let Save {
        task,
        expect,
        status,
        source,
        ..
    } = edit;
    ensure!(
        valid_task(task),
        "use a short task id such as invoice-retry (up to {TASK_ID_LIMIT} characters)"
    );
    ensure!(
        matches!(status.as_str(), "active" | "blocked" | "done") && *expect >= 0,
        "invalid status or expected revision"
    );
    ensure!(
        *expect != 0 || edit.goal.is_some(),
        "create with --goal or update with --expect <revision>"
    );
    if status == "done" {
        ensure!(
            edit.next_step.is_none() && edit.evidence.is_some(),
            "done requires --evidence and no --next"
        );
    } else {
        ensure!(
            edit.next_step.is_some(),
            "active and blocked tasks require --next"
        );
    }
    ensure!(
        source.as_deref().is_none_or(valid_source),
        "source must be agent:session"
    );
    let progress = field("progress", &edit.progress, PROGRESS_LIMIT)?;
    let goal = optional_field("goal", edit.goal.as_deref(), GOAL_LIMIT)?;
    let next_step = optional_field("next step", edit.next_step.as_deref(), NEXT_LIMIT)?;
    let evidence = optional_field("evidence", edit.evidence.as_deref(), EVIDENCE_LIMIT)?;

    let previous = read(tx, project, task, None)?;
    let current = previous.as_ref().map_or(0, |old| old.revision);
    ensure!(
        current == *expect,
        "{task} is at revision {current}, expected {expect}. Read `brain resume {task}` before retrying."
    );
    let revision = current.checked_add(1).context("revision limit reached")?;
    let goal = if let Some(old) = previous {
        ensure!(
            old.status != "done",
            "{task} is complete. Use a new task id."
        );
        ensure!(
            goal.is_none_or(|g| g == old.goal),
            "goal changed. Use a new task id for a different goal."
        );
        old.goal
    } else {
        goal.context("create with --goal")?
    };
    let mut insert = tx.prepare(
        "INSERT INTO revisions
            (project, task, revision, status, goal, progress, next_step, evidence, source, recorded_at, head, files)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING *",
    )?;
    let mut rows = insert.query(params![
        project.key(),
        task,
        revision,
        status,
        goal,
        progress,
        next_step,
        evidence,
        source,
        now_ms,
        seen.head,
        serde_json::to_string(&seen.hashes)?
    ])?;
    record(rows.next()?.context("missing inserted checkpoint")?)
}

#[cfg(test)]
mod tests;
