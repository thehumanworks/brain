//! The files of a note go only after the commit that lets go of them, because a
//! commit can fail. A crash in between must not leave them for a week, so a list
//! of what to delete is written first. The next event compares it with the
//! journal. The same list covers a history whose note is not committed yet.
//! What a whole project has to lose is a row in the journal instead, so that it is
//! owed exactly if the change was committed.
use super::{
    history,
    records::Gone,
    sidecar::{self, beside, idle},
    trail,
};
use crate::{
    policy::{CLEANUP_BATCH, MIN_LOCK_WAIT, NOTE_LIFETIME},
    store::{Store, suffix},
};
use anyhow::Result;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

const LIST: &str = ".gone";

/// The time in a row that says what is owed. No session has it, so the index
/// finds these rows, and no version of Brain takes one for expired.
const OWED: i64 = i64::MAX;

/// What a project loses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Erase {
    All,
    /// What the agents did. The turns stay.
    Calls,
}

impl Erase {
    fn row(self) -> &'static str {
        match self {
            Self::All => "erase:all",
            Self::Calls => "erase:calls",
        }
    }

    /// Delete these files of a project now.
    pub fn files(self, store: &Store, project: &str) -> io::Result<()> {
        trail::forget_all(store, project)?;
        match self {
            Self::All => history::forget_all(store, project),
            Self::Calls => history::forget_digests(store, project),
        }
    }

    /// Have it done once this is committed. Follow the commit with `settle`.
    pub fn owe(self, tx: &Transaction, project: &str) -> rusqlite::Result<usize> {
        tx.execute(
            "INSERT OR REPLACE INTO session_links(project,source,updated,data) VALUES(?1,?2,?3,'{}')",
            params![project, self.row(), OWED],
        )
    }
}

fn owed(db: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    db.prepare("SELECT project,source FROM session_links WHERE updated=?1")?
        .query_map([OWED], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// Delete what committed changes still owe. Call it under the journal lock.
fn erase(store: &Store, tx: &Transaction) -> Result<()> {
    for (project, row) in owed(tx)? {
        let all = [Erase::All, Erase::Calls];
        if let Some(what) = all.into_iter().find(|e| e.row() == row) {
            what.files(store, &project)?;
        }
        tx.execute(
            "DELETE FROM session_links WHERE project=?1 AND source=?2",
            [project, row],
        )?;
    }
    Ok(())
}

/// The same for a command that just committed such a change.
pub fn settle(store: &Store, db: &mut Connection) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    erase(store, &tx)?;
    Ok(tx.commit()?)
}

/// The same for any command. A project that is no longer captured has no event
/// that would do it. Only writes if something is owed.
pub fn catch_up(store: &Store) {
    let owes = |db: Connection| owed(&db).is_ok_and(|rows| !rows.is_empty());
    if store
        .existing_within(false, MIN_LOCK_WAIT)
        .is_ok_and(|db| db.is_some_and(owes))
        && let Ok(Some(mut db)) = store.existing_within(true, MIN_LOCK_WAIT)
    {
        let _ = settle(store, &mut db);
    }
}

/// What one transaction leaves to be done once it is committed.
#[derive(Default)]
pub(super) struct Files {
    gone: Vec<Gone>,
    begun: Vec<PathBuf>,
}

impl Files {
    /// Finish what a crash or a failed commit left. Call it under the journal lock
    /// and before any change, so that only what is committed counts.
    pub fn open(store: &Store, tx: &Transaction, now: i64) -> Self {
        let _ = erase(store, tx);
        let _ = sweep(store, tx, now);
        Self::default()
    }

    pub fn delete(&mut self, gone: impl IntoIterator<Item = Gone>) {
        self.gone.extend(gone);
    }

    /// The history of this note is about to begin.
    pub fn begin(&mut self, store: &Store, note: Option<Gone>) {
        if let Some(note) = &note {
            write(store, note);
            self.begun.push(list(store, note));
        }
    }

    /// Call it right before the commit.
    pub fn prepare(&self, store: &Store) {
        self.gone.iter().for_each(|gone| write(store, gone));
    }

    /// Call it after the commit. If the lock is taken, the next event does this.
    pub fn finish(self, store: &Store, db: &mut Connection) {
        for path in self.begun {
            let _ = fs::remove_file(path);
        }
        if self.gone.is_empty() || db.busy_timeout(MIN_LOCK_WAIT).is_err() {
            return;
        }
        if let Ok(_lock) = db.transaction_with_behavior(TransactionBehavior::Immediate) {
            self.gone.iter().for_each(|gone| forget(store, gone));
        }
    }
}

fn list(store: &Store, gone: &Gone) -> PathBuf {
    suffix(&store.history_of(&gone.project, &gone.note), LIST)
}

fn write(store: &Store, gone: &Gone) {
    // Without the list a crash leaves the files to the slower cleanup.
    if let Ok(file) = sidecar::append(&list(store, gone), true) {
        let _ = sidecar::write(&file, std::slice::from_ref(gone));
    }
}

/// Delete what a note has beside the journal. The list goes last.
fn forget(store: &Store, gone: &Gone) {
    trail::forget(store, gone);
    let (path, list) = (
        store.history_of(&gone.project, &gone.note),
        list(store, gone),
    );
    let _ = fs::remove_file(&path);
    sidecar::remove_rest(&path, std::slice::from_ref(&list));
    let _ = fs::remove_file(list);
}

/// The ID in the name of a history, and what follows it.
fn id(name: &str) -> Option<(&str, &str)> {
    name.split_once('-')?.1.split_at_checked(16)
}

/// Act on the lists, and delete files that nobody wrote to for as long as a note
/// lives. A history can belong to a note that saw no turn for long.
fn sweep(store: &Store, tx: &Transaction, now: i64) -> Result<()> {
    let start = |kind| suffix(&store.path, kind);
    let (trails, histories) = (start(".trail-"), start(".history-"));
    let Some(dir) = store.path.parent() else {
        return Ok(());
    };
    let mut lists = Vec::new();
    let mut old = Vec::new();
    let of = |path: &Path, prefix: &Path| -> Option<String> {
        let name = path.file_name()?.to_str()?;
        Some(name.strip_prefix(prefix.file_name()?.to_str()?)?.into())
    };
    for path in beside(dir, &start("."))? {
        let history = of(&path, &histories);
        if history.as_ref().is_some_and(|name| name.ends_with(LIST)) {
            lists.push(path);
            continue;
        }
        if history.is_none() && of(&path, &trails).is_none() {
            continue;
        }
        // The older half lives as long as the newer one.
        let live = path.to_str().and_then(|s| s.strip_suffix(".old"));
        let live = live.and_then(|live| idle(Path::new(live), now));
        if live
            .or_else(|| idle(&path, now))
            .is_some_and(|ms| ms >= NOTE_LIFETIME)
        {
            old.push((path, history));
        }
    }
    // The older half first, or it would outlive the file that dates it.
    old.sort_by_key(|(path, _)| !path.to_string_lossy().ends_with(".old"));
    let batch = CLEANUP_BATCH as usize;
    lists.truncate(batch);
    old.truncate(batch);
    if lists.is_empty() && old.iter().all(|(_, history)| history.is_none()) {
        old.iter().for_each(|(path, _)| drop(fs::remove_file(path)));
        return Ok(());
    }
    // Reads every note, so whatever brought us here must not come back each time.
    let mut stmt = tx.prepare("SELECT json_extract(data,'$.trail') FROM handoffs")?;
    let known = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
    let known = known.collect::<rusqlite::Result<HashSet<_>>>()?;
    let known = |id: &str| known.contains(&Some(id.to_owned()));
    for path in lists {
        let name = of(&path, &histories).unwrap_or_default();
        let Some((id, _)) = id(&name) else { continue };
        if !known(id) {
            match sidecar::lines::<Gone>(&path, batch * 1024).pop() {
                Some(gone) if gone.note == id && list(store, &gone) == path => {
                    forget(store, &gone);
                }
                // A torn list still has its name.
                _ => sidecar::remove(&path.with_extension("")),
            }
        }
        let _ = fs::remove_file(path);
    }
    for (path, history) in old {
        let own = history.as_deref().and_then(id);
        if own.is_some_and(|(id, rest)| matches!(rest, "" | ".old") && known(id)) {
            // Its note is alive. Look again when that much time has passed.
            let live = path.to_str().and_then(|s| s.strip_suffix(".old"));
            let live = live.and_then(|live| sidecar::reader(Path::new(live)));
            if let Some(file) = live.or_else(|| sidecar::reader(&path)) {
                let _ = file.set_modified(SystemTime::now());
            }
        } else {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}
