//! Durable manual revisions and short-lived automatic notes share a transaction.
//! The only transition that creates a binding in a receiving session is a
//! successful, checked open. Selecting a candidate does not claim the task.
mod events;
mod files;
mod gate;
mod history;
mod outline;
mod records;
mod sidecar;
mod trail;
mod transcript;
mod view;

use crate::{
    journal::{self, Checkpoint, Save},
    policy::{COMPLETED_NAMES, COMPLETED_WINDOW, TRANSCRIPT_NOTE},
    project::Project,
    render::Form,
    store::{self, Store, now},
};
use anyhow::{Context, Result, ensure};
use files::Files;
use history::Event;
use records::{Note, Session};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use trail::Trail;
use view::{Candidate, select, stamp};

pub use events::hook;
pub use outline::Range;
pub use trail::record;

/// What a project keeps beside the journal, deleted together with its notes.
pub fn forget_project(store: &Store, p: &Project) -> std::io::Result<()> {
    trail::forget_all(store, p)?;
    history::forget_all(store, p)
}

/// What the agents did in a project. The turns stay.
pub fn forget_calls(store: &Store, p: &Project) -> std::io::Result<()> {
    trail::forget_all(store, p)?;
    history::forget_digests(store, p)
}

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
    found.point(store, p, &mut out);
    Ok(out)
}

/// A read of the history of a task.
pub enum Past<'a> {
    /// The full read plus every turn, checkpoint and tool call, or an outline.
    /// With a range always the outline of these turns.
    Timeline(Option<Range>),
    Turns(Range),
    Search(&'a str, Option<Range>),
}

/// `form` is how the caller prints it, because a read has a size limit.
pub fn past(store: &Store, p: &Project, handle: &str, wanted: &Past, form: Form) -> Result<Value> {
    let db = store
        .existing(false)?
        .context("no handovers in this project")?;
    let tx = db.unchecked_transaction()?;
    store::check_identity(&tx, p)?;
    let mut found =
        Candidate::read(&tx, p, handle, now())?.context("no matching handover in this project")?;
    let saves = journal::history(&tx, p, handle)?;
    drop(tx);
    found.follow(store, p);
    if matches!(wanted, Past::Timeline(_)) {
        found.verify(p);
    }
    let reader = found.reader(store, p, &saves, form);
    let range = match wanted {
        Past::Turns(range) => return reader.turns(*range),
        Past::Search(text, range) => return reader.search(text, *range),
        Past::Timeline(range) => *range,
    };
    let pointed = found.pointed(store, p);
    let transcript = pointed.then(|| {
        let args = ["resume", handle, "--transcript", "--json"];
        let shown = if form == Form::Json { 4 } else { 3 };
        view::command(store, &args[..shown])
    });
    reader.timeline(found.detail(store.gap(p))?, transcript.flatten(), range)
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
    entry.point(store, p, &mut out);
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
    let mut files = Files::open(store, &tx, time);
    files.delete(records::cleanup(&tx, time)?);
    files.delete(records::retire(&tx, p, &edit.task, time)?);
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
        files.delete(note.gone(p.key()));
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
        let event = (Event::None, time, None);
        history::record((store, &mut files), p, &mut note, event, Default::default())?;
        note.save(&tx, p, &edit.task, time)?;
        if attach && let Some(s) = &mut session {
            s.bind(&edit.task, &note);
        }
    }
    if attach && let (Some(s), Some(source)) = (&mut session, edit.source.as_ref()) {
        s.menu = None;
        let mine = s.link.as_ref().and(note.trail.as_deref());
        trail::mark(store, p, source, s, mine, time, false);
        s.put(&tx, p, source, time)?;
    }
    files.prepare(store);
    tx.commit()?;
    files.finish(store, &mut db);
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
    session: Session,
    entries: Vec<Candidate>,
}

fn lookup(
    db: &Connection,
    p: &Project,
    reference: &str,
    source: &str,
    time: i64,
) -> Result<Option<Lookup>> {
    if !store::enabled(db, p)? {
        return Ok(None);
    }
    let Some(session) = Session::get(db, p, source, time)? else {
        return Ok(None);
    };
    let Some((task, selection)) = session.offered(reference, time) else {
        return Ok(None);
    };
    let entries = select(db, p, source, task, time)?;
    if entries.is_empty() || stamp(&entries)? != selection {
        return Ok(None);
    }
    Ok(Some(Lookup { session, entries }))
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
    let Some(source) = source else {
        return Ok(None);
    };
    if !reference.starts_with("h.") || reference.len() != 34 || store.gap(p) {
        return Ok(None);
    }
    let Some(mut db) = store.existing(true)? else {
        return Ok(None);
    };
    let mut pending = {
        let tx = db.transaction()?;
        let Some(offer) = lookup(&tx, p, reference, source, now())? else {
            return Ok(None);
        };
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
    let Some(mut checked) = lookup(&tx, p, reference, source, time)? else {
        return Ok(None);
    };
    if store.gap(p) || stamp(&checked.entries)? != stamp(&pending.entries)? {
        return Ok(None);
    }
    let mut files = Files::open(store, &tx, time);
    let s = &mut checked.session;
    s.offer = None;
    // Any entry uses up the menu.
    let menu = s.menu.take();
    let result = if let [entry] = pending.entries.as_slice() {
        let token = store::nonce()?;
        // What the user is told about the task does not depend on the way here.
        let result = entry.automatic(store, p, &token)?;
        // Another session can have joined since the first read.
        let note = checked.entries.pop().and_then(|c| c.note);
        let mut note = note.context("missing draft")?;
        if let Some(menu) = menu
            && let Some(joined) = s.fold(
                (&tx, store, &mut files),
                p,
                source,
                menu.shown,
                (&entry.handle, note.clone()),
                time,
            )?
        {
            note = joined;
        }
        s.bind(&entry.handle, &note);
        s.turn = Some(token);
        s.join(&tx, p, source, time)?;
        if store.transcripts(p) {
            // The session may be killed before its next event.
            s.point(&tx, p, time)?;
        }
        let id = note.trail.as_deref();
        trail::mark(store, p, source, s, id, time, false);
        result
    } else {
        let (result, menu) = view::menu(store, &pending.entries, time)?;
        s.menu = Some(menu);
        result
    };
    s.put(&tx, p, source, time)?;
    files.prepare(store);
    tx.commit()?;
    files.finish(store, &mut db);
    Ok(Some(result))
}

#[cfg(test)]
mod tests;
