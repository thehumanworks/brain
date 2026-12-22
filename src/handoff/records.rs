//! Small, replaceable notes. SQLite indexes the lookup keys. Everything else is
//! typed JSON so an event updates one complete snapshot, never half a turn.
use super::gate::Excerpt;
use crate::{
    policy::{CLEANUP_BATCH, NOTE_LIFETIME, OFFER_LIFETIME, TURN_LIFETIME},
    project::Project,
    store::{digest, nonce, schema_version},
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    #[default]
    Manual,
    Pending,
    Answered,
    Interrupted,
    Uncertain,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Note {
    /// Every change invalidates an outstanding lookup, even a reply to the same request.
    pub version: String,
    /// One generation per substantive user request. None before capture.
    pub generation: Option<String>,
    pub covered_revision: Option<i64>,
    pub source: Option<String>,
    pub phase: Phase,
    pub request: Option<Excerpt>,
    pub previous_request: Option<Excerpt>,
    pub answer: Option<Excerpt>,
    /// The stored request lacks context that only its own session had.
    pub limited: bool,
    /// Some stored text was shortened or omitted, in the request or the reply.
    #[serde(default)]
    pub partial: bool,
    /// The session that received the request. A reader only sees the excerpt.
    #[serde(default)]
    pub requested_by: Option<String>,
    pub conflict: bool,
    pub head: Option<String>,
    pub updated: i64,
}

impl Note {
    fn expire(&mut self) {
        self.request = None;
        self.previous_request = None;
        self.answer = None;
    }

    pub fn save(&mut self, tx: &Transaction, p: &Project, handle: &str, now: i64) -> Result<()> {
        self.version = nonce()?;
        self.updated = now;
        tx.execute("INSERT INTO handoffs(project,handle,updated,data) VALUES (?1,?2,?3,?4)
                    ON CONFLICT(project,handle) DO UPDATE SET updated=excluded.updated, data=excluded.data",
                   params![p.key(),handle,now,serde_json::to_string(self)?])?;
        Ok(())
    }

    pub fn read(db: &Connection, p: &Project, handle: &str, now: i64) -> Result<Option<Self>> {
        if schema_version(db)? == 0 {
            return Ok(None);
        }
        let row = db
            .query_row(
                "SELECT data FROM handoffs WHERE project=?1 AND handle=?2",
                params![p.key(), handle],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        match row {
            Some(json) => parse(handle, &json, now),
            None => Ok(None),
        }
    }

    pub fn all(db: &Connection, p: &Project, now: i64) -> Result<BTreeMap<String, Self>> {
        if schema_version(db)? == 0 {
            return Ok(BTreeMap::new());
        }
        let mut stmt = db.prepare("SELECT handle,data FROM handoffs WHERE project=?1")?;
        let mut rows = stmt.query([p.key()])?;
        let mut notes = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let handle: String = row.get(0)?;
            if let Some(note) = parse(&handle, row.get_ref(1)?.as_str()?, now)? {
                notes.insert(handle, note);
            }
        }
        Ok(notes)
    }
}

fn parse(handle: &str, data: &str, now: i64) -> Result<Option<Note>> {
    let mut note: Note = serde_json::from_str(data)?;
    if !(0..NOTE_LIFETIME).contains(&(now.saturating_sub(note.updated))) {
        if handle.starts_with('@') {
            return Ok(None);
        }
        note.expire();
    }
    Ok(Some(note))
}

/// Limit cleanup on the synchronous hook path. Expired prose on disk is never
/// returned, even while a backlog of expired rows awaits physical cleanup.
pub(super) fn cleanup(tx: &Transaction, now: i64) -> Result<()> {
    // The request expires. A session can still resume its named task
    // weeks later. Keep only its binding so new input invalidates that
    // checkpoint instead of creating an unrelated note.
    let mut links = tx.prepare(
        "SELECT project,source,data FROM session_links WHERE updated>0 AND updated<=?1 LIMIT ?2",
    )?;
    let old = links
        .query_map([now - TURN_LIFETIME, CLEANUP_BATCH], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (project, source, json) in old {
        let saved: Session = serde_json::from_str(&json)?;
        if let Some(kept) = saved.binding_only() {
            tx.execute(
                "UPDATE session_links SET updated=0, offer=NULL, turn=NULL, data=?3
                WHERE project=?1 AND source=?2",
                params![project, source, serde_json::to_string(&kept)?],
            )?;
        } else {
            tx.execute(
                "DELETE FROM session_links WHERE project=?1 AND source=?2",
                params![project, source],
            )?;
        }
    }
    let mut stmt = tx.prepare(
        "SELECT project,handle,data FROM handoffs WHERE updated>0 AND updated<=?1 LIMIT ?2",
    )?;
    let rows = stmt
        .query_map([now - NOTE_LIFETIME, CLEANUP_BATCH], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (project, handle, data) in rows {
        if handle.starts_with('@') {
            tx.execute(
                "DELETE FROM handoffs WHERE project=?1 AND handle=?2",
                params![project, handle],
            )?;
        } else {
            // A tombstone must survive expiry. Deleting the invalidation would
            // let an old, now contradicted, checkpoint look current again.
            let mut note: Note = serde_json::from_str(&data)?;
            note.expire();
            tx.execute(
                "UPDATE handoffs SET updated=0,data=?3 WHERE project=?1 AND handle=?2",
                params![project, handle, serde_json::to_string(&note)?],
            )?;
        }
    }
    Ok(())
}

fn remove_draft(tx: &Transaction, p: &Project, id: &str) -> Result<()> {
    ensure!(id.starts_with('@'), "expected automatic draft");
    tx.execute(
        "DELETE FROM handoffs WHERE project=?1 AND handle=?2",
        params![p.key(), id],
    )?;
    Ok(())
}

/// Naming a draft moves every session that shares it. Otherwise a correction from
/// the original author would start a new note and leave the named plan current.
pub(super) fn name_draft(tx: &Transaction, p: &Project, id: &str, task: &str) -> Result<()> {
    remove_draft(tx, p, id)?;
    tx.execute(
        "UPDATE session_links SET data=json_set(data,'$.link.handle',?3)
            WHERE project=?1 AND json_extract(data,'$.link.handle')=?2",
        params![p.key(), id, task],
    )?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Binding {
    pub handle: String,
    pub version: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Offer {
    pub digest: String,
    pub explicit: Option<String>,
    pub selection: String,
    pub created: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Session {
    pub armed: bool,
    #[serde(default)]
    pub reminded: bool,
    pub link: Option<Binding>,
    pub offer: Option<Offer>,
    pub turn: Option<String>,
    pub awaiting: bool,
    pub ambiguous: bool,
    pub native_id: Option<String>,
    pub recent: Vec<String>,
}

impl Session {
    pub fn bind(&mut self, handle: &str, note: &Note) {
        self.link = Some(Binding {
            handle: handle.into(),
            version: note.version.clone(),
        });
    }

    pub fn put(&self, tx: &Transaction, p: &Project, source: &str, now: i64) -> Result<()> {
        tx.execute("INSERT INTO session_links(project,source,updated,offer,turn,data) VALUES(?1,?2,?3,?4,?5,?6)
                    ON CONFLICT(project,source) DO UPDATE SET updated=excluded.updated,
                    offer=excluded.offer,turn=excluded.turn,data=excluded.data",
            params![p.key(),source,now,self.offer.as_ref().map(|o| &o.digest),
                self.turn.as_deref().map(digest),serde_json::to_string(self)?])?;
        Ok(())
    }

    fn binding_only(self) -> Option<Self> {
        let link = self.link.filter(|l| !l.handle.starts_with('@'))?;
        Some(Self {
            link: Some(link),
            ..Self::default()
        })
    }

    pub fn get(db: &Connection, p: &Project, source: &str, now: i64) -> Result<Option<Self>> {
        let row: Option<(i64, String)> = db
            .query_row(
                "SELECT updated,data FROM session_links WHERE project=?1 AND source=?2",
                params![p.key(), source],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((updated, json)) = row else {
            return Ok(None);
        };
        let session: Self = serde_json::from_str(&json)?;
        if !(0..TURN_LIFETIME).contains(&now.saturating_sub(updated)) {
            return Ok(session.binding_only());
        }
        Ok(Some(session))
    }

    pub fn clear_task(tx: &Transaction, p: &Project, handle: &str) -> Result<()> {
        tx.execute(
            "DELETE FROM session_links WHERE project=?1 AND json_extract(data,'$.link.handle')=?2",
            params![p.key(), handle],
        )?;
        Ok(())
    }

    pub fn by_offer(
        db: &Connection,
        p: &Project,
        reference: &str,
        now: i64,
    ) -> Result<Option<String>> {
        Ok(db
            .query_row(
                "SELECT source FROM session_links WHERE project=?1 AND offer=?2 AND updated>?3",
                params![p.key(), digest(reference), now - OFFER_LIFETIME],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn by_turn(db: &Connection, p: &Project, token: &str, now: i64) -> Result<Option<String>> {
        Ok(db
            .query_row(
                "SELECT source FROM session_links WHERE project=?1 AND turn=?2 AND updated>?3",
                params![p.key(), digest(token), now - TURN_LIFETIME],
                |r| r.get(0),
            )
            .optional()?)
    }
}
