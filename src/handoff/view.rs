//! Build the same decision for a manual read and a hook. Only a historical
//! read can expose a superseded next step.
use super::{
    records::{Choice, Menu, Note, Phase},
    trail::Trail,
};
use crate::{
    journal::{self, Checkpoint},
    policy::{DRAFT_LABEL, LOOKUP_LIMIT, MENU_LABEL, MENU_SIZE, age},
    project::Project,
    store::{Store, digest, nonce},
};
use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

pub(super) struct Candidate {
    pub handle: String,
    pub note: Option<Note>,
    pub saved: Option<Checkpoint>,
    draft_head_changed: Option<bool>,
    trail: Trail,
}

impl Candidate {
    pub fn read(db: &Connection, p: &Project, handle: &str, now: i64) -> Result<Option<Self>> {
        let note = Note::read(db, p, handle, now)?;
        let mut saved = journal::read(db, p, handle, None)?;
        if let (Some(c), Some(n)) = (&mut saved, &note) {
            c.credit(n.traced.as_ref());
        }
        if saved.is_none() && (note.is_none() || !handle.starts_with('@')) {
            return Ok(None);
        }
        Ok(Some(Self {
            handle: handle.into(),
            draft_head_changed: None,
            trail: Trail::default(),
            note,
            saved,
        }))
    }

    /// Add what its sessions did. Reads files, so call it without a lock.
    pub fn follow(&mut self, store: &Store, p: &Project) {
        if let Some(note) = &self.note {
            self.trail = Trail::of(store, p, note);
        }
    }

    pub fn list(db: &Connection, p: &Project, now: i64) -> Result<Vec<Self>> {
        let mut notes = Note::all(db, p, now)?;
        let mut entries = Vec::new();
        for mut c in journal::list(db, p)? {
            if c.status == "done" {
                continue;
            }
            let note = notes.remove(&c.task);
            if let Some(n) = &note {
                c.credit(n.traced.as_ref());
            }
            entries.push(Self {
                handle: c.task.clone(),
                note,
                saved: Some(c),
                draft_head_changed: None,
                trail: Trail::default(),
            });
        }
        for (handle, note) in notes {
            if handle.starts_with('@') {
                entries.push(Self {
                    handle,
                    note: Some(note),
                    saved: None,
                    draft_head_changed: None,
                    trail: Trail::default(),
                });
            }
        }
        entries.sort_by_key(|c| std::cmp::Reverse(c.time()));
        Ok(entries)
    }

    fn time(&self) -> i64 {
        let saved = self.saved.as_ref().map_or(0, |c| c.recorded_at);
        saved.max(self.note.as_ref().map_or(0, |n| n.updated))
    }

    pub fn summary(&self) -> Value {
        let mut out = match &self.saved {
            Some(c) => json!({"task":c.task,"revision":c.revision,"status":c.status,"goal":c.goal}),
            None => {
                let note = self.note.as_ref().expect("draft");
                json!({"task":self.handle,"status":note.phase,"kind":"draft",
                    "goal":cut(self.goal(),DRAFT_LABEL),"source":note.source})
            }
        };
        self.outline(&mut out, DRAFT_LABEL);
        // Not an age, or the same list would never print the same twice.
        out["updated_at"] = json!(self.time());
        out
    }

    fn goal(&self) -> &str {
        if let Some(c) = &self.saved {
            return &c.goal;
        }
        // A later "try it" says nothing about the task.
        let note = self.note.as_ref().expect("draft");
        let first = note.first_request().map(|(r, _)| r);
        first
            .or(note.request.as_ref())
            .map_or("Unconfirmed request", |r| r)
    }

    /// What tells a task from the others when its first words do not.
    fn outline(&self, out: &mut Value, width: usize) {
        let note = self.note.as_ref();
        if let Some(n) = note {
            let first = n.first_request().map(|(r, _)| &**r);
            if let Some(first) = first.filter(|_| self.saved.is_some()) {
                out["first_request"] = json!(cut(first, width));
            }
            if let Some(latest) = n.request.as_deref().filter(|r| Some(*r) != first) {
                out["latest_request"] = json!(cut(latest, width));
            }
            if n.phase != Phase::Manual {
                out["last_turn"] = json!(n.phase);
            }
        }
        let saved = self.saved.as_ref().and_then(|c| c.source.as_ref());
        let source = note.and_then(|n| n.source.as_ref()).or(saved);
        if let Some(client) = source.and_then(|s| s.split(':').next()) {
            out["client"] = json!(client);
        }
    }

    pub fn verify(&mut self, p: &Project) {
        if let Some(cp) = self.saved.as_mut() {
            journal::verify(cp, p);
        } else if let Some(note) = &self.note {
            let head = p.head();
            self.draft_head_changed =
                (head.is_some() || note.head.is_some()).then_some(head != note.head);
        }
    }

    /// The saved revision was written with knowledge of the latest request.
    fn covered(&self) -> bool {
        let covered = self.note.as_ref().and_then(|n| n.covered_revision);
        covered.is_some() && covered == self.saved.as_ref().map(|c| c.revision)
    }

    fn reason(&self, gap: bool) -> Option<&'static str> {
        if gap {
            return Some("missed_event");
        }
        if let Some(note) = &self.note {
            if note.conflict {
                return Some("concurrent_work");
            }
            // A shortened reply takes nothing away from an explicit save.
            if note.limited || (note.partial && !self.covered()) {
                return Some("incomplete_capture");
            }
            if matches!(note.phase, Phase::Uncertain) {
                return Some("unconfirmed_turn");
            }
        }
        if let Some(c) = &self.saved {
            if c.status == "done" {
                return Some("completed");
            }
            if !self.covered() {
                return Some(match self.note.as_ref().map(|n| n.phase) {
                    Some(Phase::Pending | Phase::Interrupted) => "newer_unanswered_request",
                    Some(Phase::Answered) => "newer_request",
                    _ => "unverified_checkpoint",
                });
            }
            if self
                .note
                .as_ref()
                .is_some_and(|n| n.phase == Phase::Interrupted)
            {
                return Some("interrupted");
            }
            if c.status == "blocked" {
                return Some("blocked");
            }
            if c.head_changed == Some(true) {
                return Some("head_changed");
            }
            if c.changed_files.as_ref().is_some_and(|v| !v.is_empty()) {
                return Some("files_changed");
            }
            if c.head_changed.is_none() {
                return Some("head_unknown");
            }
            if c.files.is_empty() {
                return Some("no_files_tracked");
            }
        } else if !self
            .note
            .as_ref()
            .is_some_and(|n| n.phase == Phase::Answered)
        {
            return Some("unanswered_request");
        } else if self.draft_head_changed == Some(true) {
            return Some("head_changed");
        }
        None
    }

    pub fn detail(&self, gap: bool) -> Result<Value> {
        let reason = self.reason(gap);
        let mut out = if let Some(c) = &self.saved {
            serde_json::to_value(c)?
        } else {
            let n = self.note.as_ref().expect("draft");
            json!({"task":self.handle,"status":n.phase,"recorded_at":n.updated,
                  "source":n.source,"head":n.head,"head_changed":self.draft_head_changed,"next_step":null})
        };
        if let Some(n) = &self.note {
            if let Some(v) = &n.request {
                out["latest_request"] = json!(v);
            }
            if let Some(v) = &n.previous_request {
                out["previous_request"] = json!(v);
            }
            if let Some(v) = &n.answer {
                out["reported_reply"] = json!(v);
            }
            // A session that only opened the task acts on it before it reports.
            let last = self.trail.last_source(n.updated).or(n.source.as_ref());
            if last.is_some() {
                out["latest_source"] = json!(last);
            }
            if let Some((first, shortened)) = n.first_request()
                && Some(&**first) != n.request.as_deref()
            {
                out["first_request"] = json!(first);
                if shortened {
                    out["first_request_shortened"] = json!(true);
                }
            }
            if n.turns() > 0 {
                out["turns"] = json!(n.turns());
            }
            if n.dropped > 0 {
                out["dropped"] = json!(n.dropped);
            }
            if n.limited || n.partial {
                out["excerpts_only"] = json!(true);
            }
            let (files, more) = self.trail.files();
            if !files.is_empty() {
                out["files_edited"] = json!(files);
            }
            if more > 0 {
                out["files_edited_more"] = json!(more);
            }
            // In the turn nobody answered, or after the last answer when a
            // receiver carried on and has not reported back.
            let since = match n.phase {
                Phase::Answered | Phase::Manual => n.updated,
                _ => n.log.last().map_or(0, |t| t.at),
            };
            if let Some(command) = self.trail.last_command(since) {
                out["last_command"] = command;
            }
            if self.trail.dropped > 0 {
                out["dropped_tools"] = json!(self.trail.dropped);
            }
        }
        if let Some(reason) = reason {
            if let Some(saved) = &self.saved {
                // Manual inspection preserves what the writer reported even
                // when they provided no verifiable files. Never automate it.
                match reason {
                    "blocked" => out["unblock_condition"] = json!(saved.next_step),
                    "head_unknown" | "no_files_tracked" => {
                        out["unverified_next"] = json!(saved.next_step)
                    }
                    _ => (),
                }
            }
            out["next_step"] = Value::Null;
            out["reason"] = json!(reason);
            out["kind"] = json!("review");
        } else {
            out["kind"] = json!(if self.saved.is_some() {
                "checkpoint"
            } else {
                "draft"
            });
        }
        Ok(out)
    }

    /// Everything Brain still has about the task, in time order. Superseded next
    /// steps stay out of it. A reader has to pin a revision to see one.
    pub fn timeline(&self, revisions: &[Checkpoint]) -> Vec<Value> {
        let log = self.note.iter().flat_map(|n| &n.log).map(|t| {
            let mut entry = json!({"type":"turn","at":t.at,"source":t.source,"request":t.request,
                "reply":t.reply,"end":t.end,"shortened":t.shortened});
            if t.request.is_none() {
                // The session was only asked to continue.
                entry.as_object_mut().unwrap().remove("request");
            }
            (t.at, entry)
        });
        let saves = revisions.iter().map(|c| {
            let entry = json!({"type":"checkpoint","at":c.recorded_at,"revision":c.revision,
                "status":c.status,"progress":c.progress,"evidence":c.evidence,"source":c.source});
            (c.recorded_at, entry)
        });
        let mut all: Vec<_> = log.chain(saves).chain(self.trail.entries()).collect();
        all.sort_by_key(|(at, _)| *at);
        all.into_iter().map(|(_, entry)| entry).collect()
    }

    /// Some client's session file is on record and the project still allows it.
    pub fn pointed(&self, store: &Store, p: &Project) -> bool {
        let note = self.note.as_ref();
        note.is_some_and(|n| !n.transcripts.is_empty()) && store.transcripts(p)
    }

    pub fn automatic(&self, store: &Store, p: &Project, turn: &str) -> Result<Value> {
        let mut out = self.detail(false)?;
        out["turn"] = json!(turn);
        // No raw file lists, opaque session IDs or historical commands are needed
        // in a bounded lookup. An explicit 'resume task' supplies full details.
        for field in ["files", "head", "recorded_at", "source", "unverified_next"] {
            out.as_object_mut().unwrap().remove(field);
        }
        if let Some(source) = self.note.as_ref().and_then(|n| n.source.as_ref()) {
            out["source"] = json!(source.split(':').next());
        }
        if self.trail.is_empty() {
            remove(&mut out, "latest_source");
        } else if let Some(last) = out["latest_source"].as_str() {
            out["latest_source"] = json!(last.split(':').next());
        }
        let history = command(store, &["resume", &self.handle, "--timeline", "--json"]);
        let earlier = self.earlier(store, p);
        compact(out, earlier, !self.trail.is_empty(), history)
    }

    /// The task has more text than the record shows.
    fn earlier(&self, store: &Store, p: &Project) -> bool {
        self.note.as_ref().is_some_and(|n| n.turns() > 1)
            || self.saved.as_ref().is_some_and(|c| c.revision > 1)
            || self.pointed(store, p)
    }

    /// The command that prints everything, if there is more than this record.
    pub fn history(&self, store: &Store, p: &Project) -> Option<String> {
        let more = self.earlier(store, p) || !self.trail.is_empty();
        more.then(|| command(store, &["resume", &self.handle, "--timeline", "--json"]))?
    }
}

pub(super) fn select(
    db: &Connection,
    p: &Project,
    from: &str,
    explicit: Option<&str>,
    now: i64,
) -> Result<Vec<Candidate>> {
    let mut found = if let Some(id) = explicit {
        Candidate::read(db, p, id, now)?.into_iter().collect()
    } else {
        Candidate::list(db, p, now)?
    };
    found.retain(|c| {
        let saved = c.saved.as_ref();
        let source = c
            .note
            .as_ref()
            .and_then(|n| n.source.as_deref())
            .or_else(|| saved.and_then(|c| c.source.as_deref()));
        // Never bring pre-enrollment records from a reused path to another
        // harness. Legacy tasks remain available via an explicit manual read.
        // A session can name its own earlier task, but never gets it by default.
        c.note.is_some()
            && (explicit.is_some() || source != Some(from))
            && !saved.is_some_and(|s| s.status == "done")
    });
    Ok(found)
}

pub(super) fn stamp(entries: &[Candidate]) -> Result<String> {
    let versions: Vec<_> = entries
        .iter()
        .map(|c| {
            (
                &c.handle,
                c.note
                    .as_ref()
                    .map(|n| (&n.version, n.request.is_some(), n.answer.is_some())),
                c.saved.as_ref().map(|s| s.revision),
            )
        })
        .collect();
    Ok(digest(&serde_json::to_string(&versions)?))
}

fn cut(text: &str, width: usize) -> String {
    text.chars().take(width).collect()
}

/// Each entry has its own reference, so the choice binds like a direct offer.
pub(super) fn menu(store: &Store, entries: &[Candidate], now: i64) -> Result<(Value, Menu)> {
    ensure!(!entries.is_empty(), "empty selection");
    let shown = &entries[..entries.len().min(MENU_SIZE)];
    let mut choices = Vec::new();
    let mut commands = Vec::new();
    for c in shown {
        let reference = format!("h.{}", nonce()?);
        commands.push(command(store, &["resume", "--open", &reference, "--json"]));
        choices.push(Choice {
            digest: digest(&reference),
            handle: c.handle.clone(),
            selection: stamp(std::slice::from_ref(c))?,
        });
    }
    let more = entries.len() - shown.len();
    // Shorter labels for all of them rather than fewer entries.
    for width in (0..=MENU_LABEL).rev() {
        let options = shown.iter().zip(&commands).map(|(c, open)| {
            let mut out = json!({"task":c.handle,"goal":cut(c.goal(), width)});
            c.outline(&mut out, width);
            out["age"] = json!(age(now - c.time()));
            out["open"] = json!(open);
            out
        });
        let options: Vec<_> = options.collect();
        let mut out = json!({"kind":"choose","count":entries.len(),"options":options});
        if more > 0 {
            out["more"] = json!(more);
            out["list"] = json!(command(store, &["resume", "--json"]));
        }
        if fits(&out)? {
            let menu = Menu {
                shown: now,
                asked: now,
                choices,
            };
            return Ok((out, menu));
        }
    }
    anyhow::bail!("cannot fit menu safely")
}

fn fits(v: &Value) -> Result<bool> {
    Ok(serde_json::to_vec(v)?.len() < LOOKUP_LIMIT)
}

/// A command for the reader to run, unless the database path cannot be shown safely.
pub(super) fn command(store: &Store, args: &[&str]) -> Option<String> {
    let mut parts = vec!["brain"];
    if let Some(db) = &store.explicit {
        let path = db.to_str()?;
        if path.contains(char::is_control) || path.contains(char::from(96)) {
            return None;
        }
        parts.extend(["--db", path]);
    }
    parts.extend(args);
    Some(shell_words::join(parts))
}

/// Fields that only tell what was done. Unlike text they cannot hold a correction.
const TRAIL: [&str; 3] = ["files_edited", "last_command", "files_from_trail"];
const TRAIL_NOTES: [&str; 3] = ["files_edited_more", "latest_source", "dropped_tools"];

fn remove(out: &mut Value, field: &str) -> bool {
    out.as_object_mut().unwrap().remove(field).is_some()
}

/// Names the command for the full history whenever the record leaves some out.
/// `earlier` text and a trail (`traced`) are both reasons to read it.
pub(super) fn compact(
    mut out: Value,
    earlier: bool,
    traced: bool,
    history: Option<String>,
) -> Result<Value> {
    // Without its trail, this record decides whether the reader has to review.
    let mut bare = out.clone();
    for field in TRAIL.iter().chain(&TRAIL_NOTES) {
        remove(&mut bare, field);
    }
    if let Some(command) = &history {
        if earlier {
            bare["history"] = json!(command);
        }
        if earlier || traced {
            out["history"] = json!(command);
        }
    }
    if fits(&out)? {
        return Ok(out);
    }
    if fits(&bare)? {
        out["trail_omitted"] = json!(true);
        for field in TRAIL.iter().chain(&TRAIL_NOTES) {
            remove(&mut out, field);
            if fits(&out)? {
                return Ok(out);
            }
        }
        let mut flagged = bare.clone();
        flagged["trail_omitted"] = json!(true);
        return Ok(if fits(&flagged)? { flagged } else { bare });
    }
    if let Some(command) = history {
        out["history"] = json!(command);
    }
    // Never cut in the middle of an instruction or silently drop a warning.
    // Suppress actions and send the user to the explicit read for full text.
    out["kind"] = json!("review");
    out["next_step"] = Value::Null;
    out["truncated"] = json!(true);
    if out.get("reason").is_none() {
        out["reason"] = json!("open_full_record");
    }
    for field in TRAIL {
        if remove(&mut out, field) {
            out["trail_omitted"] = json!(true);
        }
    }
    if fits(&out)? {
        return Ok(out);
    }
    for field in [
        "reported_reply",
        "previous_request",
        "first_request",
        "changed_files",
        "evidence",
        "unblock_condition",
        "progress",
        "goal",
        "latest_request",
    ] {
        remove(&mut out, field);
        if fits(&out)? {
            return Ok(out);
        }
    }
    anyhow::bail!("cannot fit handover safely")
}
