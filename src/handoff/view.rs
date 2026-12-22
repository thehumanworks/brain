//! Build the same decision for a manual read and a hook. Only a historical
//! read can expose a superseded next step.
use super::records::{Note, Phase};
use crate::{
    journal::{self, Checkpoint},
    policy::{DRAFT_LABEL, LOOKUP_LIMIT, MENU_LABEL, MENU_SIZE},
    project::Project,
    store::digest,
};
use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

pub(super) struct Candidate {
    pub handle: String,
    pub note: Option<Note>,
    pub saved: Option<Checkpoint>,
    draft_head_changed: Option<bool>,
}

impl Candidate {
    pub fn read(db: &Connection, p: &Project, handle: &str, now: i64) -> Result<Option<Self>> {
        let note = Note::read(db, p, handle, now)?;
        let saved = journal::read(db, p, handle, None)?;
        if saved.is_none() && (note.is_none() || !handle.starts_with('@')) {
            return Ok(None);
        }
        Ok(Some(Self {
            handle: handle.into(),
            draft_head_changed: None,
            note,
            saved,
        }))
    }

    pub fn list(db: &Connection, p: &Project, now: i64) -> Result<Vec<Self>> {
        let mut notes = Note::all(db, p, now)?;
        let mut entries = Vec::new();
        for c in journal::list(db, p)? {
            if c.status == "done" {
                continue;
            }
            entries.push(Self {
                handle: c.task.clone(),
                note: notes.remove(&c.task),
                saved: Some(c),
                draft_head_changed: None,
            });
        }
        for (handle, note) in notes {
            if handle.starts_with('@') {
                entries.push(Self {
                    handle,
                    note: Some(note),
                    saved: None,
                    draft_head_changed: None,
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
        if let Some(c) = &self.saved {
            return json!({"task":c.task,"revision":c.revision,"status":c.status,"goal":c.goal});
        }
        let note = self.note.as_ref().expect("draft");
        let label = note.request.as_deref().unwrap_or("Unconfirmed request");
        json!({"task":self.handle, "status":note.phase, "kind":"draft",
               "goal":label.chars().take(DRAFT_LABEL).collect::<String>(), "source":note.source})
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
            if n.source.is_some() {
                out["latest_source"] = json!(n.source);
            }
            if n.limited || n.partial {
                out["excerpts_only"] = json!(true);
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

    fn automatic(&self, turn: &str) -> Result<Value> {
        let mut out = self.detail(false)?;
        out["turn"] = json!(turn);
        // No raw file lists, opaque session IDs or historical commands are needed
        // in a bounded lookup. An explicit 'resume task' supplies full details.
        for field in [
            "files",
            "head",
            "recorded_at",
            "source",
            "latest_source",
            "unverified_next",
        ] {
            out.as_object_mut().unwrap().remove(field);
        }
        if let Some(source) = self.note.as_ref().and_then(|n| n.source.as_ref()) {
            out["source"] = json!(source.split(':').next());
        }
        compact(out)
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

pub(super) fn response(entries: &[Candidate], token: &str) -> Result<Value> {
    if let [one] = entries {
        return one.automatic(token);
    }
    ensure!(!entries.is_empty(), "empty selection");
    let mut menu = json!({"kind":"choose","count":entries.len(),"options":[]});
    for c in entries.iter().take(MENU_SIZE) {
        let label = c.summary()["goal"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(MENU_LABEL)
            .collect::<String>();
        let item = json!({"task":c.handle,"goal":label});
        menu["options"].as_array_mut().unwrap().push(item);
        if !fits(&menu)? {
            menu["options"].as_array_mut().unwrap().pop();
            break;
        }
    }
    Ok(menu)
}

fn fits(v: &Value) -> Result<bool> {
    Ok(serde_json::to_vec(v)?.len() < LOOKUP_LIMIT)
}

fn compact(mut out: Value) -> Result<Value> {
    if fits(&out)? {
        return Ok(out);
    }
    // Never cut in the middle of an instruction or silently drop a warning.
    // Suppress actions and send the user to the explicit read for full text.
    out["kind"] = json!("review");
    out["next_step"] = Value::Null;
    out["truncated"] = json!(true);
    if out.get("reason").is_none() {
        out["reason"] = json!("open_full_record");
    }
    for field in [
        "changed_files",
        "reported_reply",
        "evidence",
        "unblock_condition",
        "progress",
        "goal",
        "previous_request",
        "latest_request",
    ] {
        out.as_object_mut().unwrap().remove(field);
        if fits(&out)? {
            return Ok(out);
        }
    }
    anyhow::bail!("cannot fit handover safely")
}
