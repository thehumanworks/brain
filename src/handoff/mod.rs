//! Durable manual revisions and short-lived automatic notes share a transaction.
//! The only transition that creates a binding in a receiving session is a
//! successful, checked open. Selecting a candidate does not claim the task.
mod events;
mod gate;
mod records;
mod trail;
mod transcript;
mod view;

use crate::{
    journal::{self, Checkpoint, Save},
    policy::{COMPLETED_NAMES, COMPLETED_WINDOW, OFFER_LIFETIME, TRANSCRIPT_NOTE},
    project::Project,
    store::{self, Store, digest, now},
};
use anyhow::{Context, Result, ensure};
use records::{Note, Session};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use trail::Trail;
use view::{Candidate, select, stamp};

pub use events::hook;
pub use trail::{forget_project, record};

pub fn list(store: &Store, p: &Project) -> Result<Vec<Value>> {
    let Some(db) = store.existing(false)? else {
        return Ok(Vec::new());
    };
    let tx = db.unchecked_transaction()?;
    store::check_identity(&tx, p)?;
    Ok(Candidate::list(&tx, p, now())?
        .iter()
        .map(Candidate::summary)
        .collect())
}

/// Recently completed tasks. A list leaves them out, which can look
/// like a lost checkpoint.
pub fn completed(store: &Store, p: &Project) -> Result<Vec<String>> {
    let Some(db) = store.existing(false)? else {
        return Ok(Vec::new());
    };
    store::check_identity(&db, p)?;
    let since = now() - COMPLETED_WINDOW;
    Ok(journal::list(&db, p)?
        .into_iter()
        .filter(|c| c.status == "done" && c.recorded_at > since)
        .take(COMPLETED_NAMES)
        .map(|c| c.task)
        .collect())
}

pub fn read(store: &Store, p: &Project, handle: &str, revision: Option<i64>) -> Result<Value> {
    let db = store
        .existing(false)?
        .context("no handovers in this project")?;
    // Even a read lock blocks commits. Release it before checking files.
    let tx = db.unchecked_transaction()?;
    store::check_identity(&tx, p)?;
    if let Some(rev) = revision {
        let mut c = journal::read(&tx, p, handle, Some(rev))?
            .context("no matching revision in this project")?;
        if let Some(note) = Note::read(&tx, p, handle, now())? {
            c.credit(note.traced.as_ref());
        }
        drop(tx);
        journal::verify(&mut c, p);
        let mut out = serde_json::to_value(c)?;
        out["kind"] = json!("historical");
        return Ok(out);
    }
    let mut found =
        Candidate::read(&tx, p, handle, now())?.context("no matching handover in this project")?;
    drop(tx);
    found.verify(p);
    found.follow(store, p);
    let mut out = found.detail(store.gap(p))?;
    if let Some(command) = found.history(store, p) {
        out["history"] = json!(command);
    }
    Ok(out)
}

/// The full read plus every turn and checkpoint Brain still has.
pub fn timeline(store: &Store, p: &Project, handle: &str) -> Result<Value> {
    let db = store
        .existing(false)?
        .context("no handovers in this project")?;
    let tx = db.unchecked_transaction()?;
    store::check_identity(&tx, p)?;
    let mut found =
        Candidate::read(&tx, p, handle, now())?.context("no matching handover in this project")?;
    let revisions = journal::history(&tx, p, handle)?;
    drop(tx);
    found.verify(p);
    found.follow(store, p);
    let mut out = found.detail(store.gap(p))?;
    out["timeline"] = json!(found.timeline(&revisions));
    out["dropped"] = json!(found.note.as_ref().map_or(0, |n| n.dropped));
    if found.pointed(store, p)
        && let Some(command) = view::command(store, &["resume", handle, "--transcript", "--json"])
    {
        out["transcript"] = json!(command);
    }
    Ok(out)
}

/// The only read that shows where the clients keep their own session files.
pub fn transcripts(store: &Store, p: &Project, handle: &str) -> Result<Value> {
    ensure!(
        store.transcripts(p),
        "transcript pointers are off in this project. They are the user's choice, see 'brain install --help'"
    );
    let db = store
        .existing(false)?
        .context("no handovers in this project")?;
    let tx = db.unchecked_transaction()?;
    store::check_identity(&tx, p)?;
    let found =
        Candidate::read(&tx, p, handle, now())?.context("no matching handover in this project")?;
    drop(tx);
    let note = found.note.iter();
    let shown: Vec<_> = note
        .flat_map(|n| &n.transcripts)
        .map(|t| t.show())
        .collect();
    Ok(json!({"task":handle,"kind":"transcript","about":TRANSCRIPT_NOTE,"transcripts":shown}))
}

pub fn current(store: &Store, p: &Project, source: &str) -> Result<Option<Value>> {
    let Some(db) = store.existing(false)? else {
        return Ok(None);
    };
    let tx = db.unchecked_transaction()?;
    if !store::enabled(&tx, p)? || store.gap(p) {
        return Ok(None);
    }
    let time = now();
    let Some(s) = Session::get(&tx, p, source, time)? else {
        return Ok(None);
    };
    let (Some(link), Some(turn)) = (s.link, s.turn) else {
        return Ok(None);
    };
    let Some(mut entry) = Candidate::read(&tx, p, &link.handle, time)? else {
        return Ok(None);
    };
    if entry.note.as_ref().map(|n| &n.version) != Some(&link.version) {
        return Ok(None);
    }
    drop(tx);
    entry.verify(p);
    entry.follow(store, p);
    let mut out = entry.detail(false)?;
    out["turn"] = json!(turn);
    Ok(Some(out))
}

/// Attach only if the writer still holds its turn. A token-less manual save
/// remains possible, but must never clear a newer request.
pub fn checkpoint(
    store: &Store,
    p: &Project,
    edit: Save,
    turn: Option<&str>,
) -> Result<Checkpoint> {
    checkpoint_with(store, p, edit, turn, || Ok(()))
}

fn checkpoint_with(
    store: &Store,
    p: &Project,
    mut edit: Save,
    turn: Option<&str>,
    between: impl FnOnce() -> Result<()>,
) -> Result<Checkpoint> {
    let mut db = store.init()?;
    let seen = journal::observe(&db, p, &edit)?;
    let mut traced = None;
    if edit.files.is_none() && edit.status != "done" {
        // Only evidence. It must not stand in the way of a save.
        let (files, lost) = edited(&db, store, p, &edit, turn).unwrap_or_default();
        traced = journal::trace(p, &seen, &files, lost);
    }
    between()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let time = now();
    store::remember_identity(&tx, p)?;
    let gone = records::cleanup(&tx, time)?;
    trail::tidy(store, &gone, time);
    if let Some(token) = turn {
        ensure!(
            !store.gap(p) && store::enabled(&tx, p)?,
            "capture is unavailable for this project"
        );
        let source = Session::by_turn(&tx, p, token, time)?
            .context("stale or unknown turn, read the task again")?;
        ensure!(
            edit.source.as_ref().is_none_or(|s| s == &source),
            "turn is from a different session"
        );
        edit.source = Some(source);
    }
    let mut session = match edit.source.as_deref() {
        Some(source) => Session::get(&tx, p, source, time)?,
        None => None,
    };
    if edit.source.is_some() && session.is_none() && store::enabled(&tx, p)? {
        session = Some(Session::default());
    }
    let mut note = Note::read(&tx, p, &edit.task, time)?.unwrap_or_default();
    let mut attach = false;
    if let Some(s) = &session
        && let Some(link) = &s.link
    {
        let same_task = link.handle == edit.task;
        let promote = link.handle.starts_with('@') && edit.expect == 0;
        if same_task || promote {
            let before = Note::read(&tx, p, &link.handle, time)?.context("expired handover")?;
            ensure!(
                before.version == link.version,
                "another agent changed the handover, read it again"
            );
            if promote {
                records::name_draft(&tx, p, &link.handle, &edit.task)?;
                note = before;
            }
            attach = true;
        }
    }
    if let Some(token) = turn {
        ensure!(
            attach && session.as_ref().and_then(|s| s.turn.as_deref()) == Some(token),
            "turn does not identify this task"
        );
    }
    if !attach
        && edit.status != "done"
        && let Some(s) = &mut session
    {
        // An explicitly sourced save also selects that task when the session
        // started without a draft or deliberately switched tasks.
        s.offer = None;
        s.turn = None;
        s.awaiting = false;
        attach = true;
    }
    if edit.status == "done" && turn.is_none() && note.generation.is_some() {
        ensure!(
            note.covered_revision == Some(edit.expect) && !note.conflict,
            "a request is unresolved, review it and close with its current --turn token"
        );
    }
    let mut saved = journal::save(&tx, p, &edit, seen, time)?;
    note.traced = traced.map(|t| t.at(saved.revision));
    saved.credit(note.traced.as_ref());
    if saved.status == "done" {
        // Completed tasks are terminal and cannot absorb future work.
        note.sessions.extend(edit.source.clone());
        if let Some(gone) = note.gone(p.key()) {
            trail::forget(store, &gone);
        }
        Session::unpoint(&tx, p.key(), &edit.task, &note.sources())?;
        Session::clear_task(&tx, p, &edit.task)?;
        tx.execute(
            "DELETE FROM handoffs WHERE project=?1 AND handle=?2",
            [p.key(), &edit.task],
        )?;
        if attach && let Some(s) = &mut session {
            s.link = None;
            s.turn = None;
            s.transcript = None;
        }
    } else {
        if note.generation.is_none() || turn.is_some() {
            note.covered_revision = Some(saved.revision);
        }
        if turn.is_some() {
            note.conflict = false;
            if note.requested_by.is_some() && note.requested_by == edit.source {
                note.limited = false;
            }
        }
        if note.generation.is_none() {
            note.source = edit.source.clone();
        }
        note.sessions.extend(edit.source.clone());
        note.save(&tx, p, &edit.task, time)?;
        if attach && let Some(s) = &mut session {
            s.bind(&edit.task, &note);
        }
    }
    if attach && let (Some(s), Some(source)) = (&session, edit.source.as_ref()) {
        let mine = s.link.as_ref().and(note.trail.as_deref());
        trail::mark(store, p, source, s, mine, time, false);
        s.put(&tx, p, source, time)?;
    }
    tx.commit()?;
    Ok(saved)
}

/// The files edited for the task this save is about, last edited first, and how
/// many more there were.
fn edited(
    db: &Connection,
    store: &Store,
    p: &Project,
    edit: &Save,
    turn: Option<&str>,
) -> Result<(Vec<String>, usize)> {
    let time = now();
    let source = match turn {
        Some(token) => Session::by_turn(db, p, token, time)?,
        None => edit.source.clone(),
    };
    let session = match &source {
        Some(source) => Session::get(db, p, source, time)?,
        None => None,
    };
    // The first save of a task gives this session's draft its name.
    let draft = session
        .and_then(|s| s.link)
        .filter(|l| l.handle.starts_with('@') && edit.expect == 0);
    let handle = draft.map_or(edit.task.clone(), |l| l.handle);
    let Some(note) = Note::read(db, p, &handle, time)? else {
        return Ok(Default::default());
    };
    Ok(Trail::of(store, p, &note).files_in(p))
}

struct Lookup {
    source: String,
    session: Session,
    entries: Vec<Candidate>,
}

fn lookup(db: &Connection, p: &Project, reference: &str, time: i64) -> Result<Option<Lookup>> {
    if !store::enabled(db, p)? {
        return Ok(None);
    }
    let Some(source) = Session::by_offer(db, p, reference, time)? else {
        return Ok(None);
    };
    let Some(session) = Session::get(db, p, &source, time)? else {
        return Ok(None);
    };
    let Some(offer) = &session.offer else {
        return Ok(None);
    };
    if offer.digest != digest(reference)
        || !(0..OFFER_LIFETIME).contains(&time.saturating_sub(offer.created))
    {
        return Ok(None);
    }
    let entries = select(db, p, &source, offer.explicit.as_deref(), time)?;
    if entries.is_empty() || stamp(&entries)? != offer.selection {
        return Ok(None);
    }
    Ok(Some(Lookup {
        source,
        session,
        entries,
    }))
}

pub fn open(
    store: &Store,
    p: &Project,
    reference: &str,
    source: Option<&str>,
) -> Result<Option<Value>> {
    open_with(store, p, reference, source, || Ok(()))
}

fn open_with(
    store: &Store,
    p: &Project,
    reference: &str,
    source: Option<&str>,
    between: impl FnOnce() -> Result<()>,
) -> Result<Option<Value>> {
    if !reference.starts_with("h.") || reference.len() != 34 || store.gap(p) {
        return Ok(None);
    }
    let Some(mut db) = store.existing(true)? else {
        return Ok(None);
    };
    let mut pending = {
        let tx = db.transaction()?;
        let Some(offer) = lookup(&tx, p, reference, now())? else {
            return Ok(None);
        };
        if source != Some(offer.source.as_str()) {
            return Ok(None);
        }
        offer
    };
    // Do the slow filesystem work without holding a SQLite write lock.
    if let [entry] = pending.entries.as_mut_slice() {
        entry.verify(p);
        entry.follow(store, p);
    }
    between()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let time = now();
    let Some(mut checked) = lookup(&tx, p, reference, time)? else {
        return Ok(None);
    };
    if store.gap(p)
        || checked.source != pending.source
        || stamp(&checked.entries)? != stamp(&pending.entries)?
    {
        return Ok(None);
    }
    let s = &mut checked.session;
    s.offer = None;
    let token = if let [entry] = pending.entries.as_slice() {
        let n = entry.note.as_ref().context("missing draft")?;
        s.bind(&entry.handle, n);
        let token = store::nonce()?;
        s.turn = Some(token.clone());
        s.join(&tx, p, &checked.source, time)?;
        if store.transcripts(p) {
            // The session may be killed before its next event.
            s.point(&tx, p, time)?;
        }
        trail::mark(
            store,
            p,
            &checked.source,
            s,
            n.trail.as_deref(),
            time,
            false,
        );
        token
    } else {
        String::new()
    };
    let result = view::response(store, p, &pending.entries, &token, time)?;
    s.put(&tx, p, &checked.source, time)?;
    tx.commit()?;
    Ok(Some(result))
}

#[cfg(test)]
mod tests;
