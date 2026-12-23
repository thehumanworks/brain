//! Small, replaceable notes. SQLite indexes the lookup keys. Everything else is
//! typed JSON so an event updates one complete snapshot, never half a turn.
use super::{files::Files, gate::Excerpt, history, transcript::Pointer};
use crate::{
    journal::Traced,
    policy::{
        CLEANUP_BATCH, DEPENDENT_REPLIES, LOG_LIMIT, NOTE_LIFETIME, OFFER_LIFETIME, TURN_LIFETIME,
    },
    project::Project,
    store::{Store, digest, nonce, schema_version},
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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

impl Phase {
    fn unresolved(self) -> bool {
        matches!(self, Self::Pending | Self::Interrupted | Self::Uncertain)
    }
}

/// One request and how it ended. History only, nothing here permits an action.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Turn {
    pub at: i64,
    /// The session that received the request, or that carried on without one.
    pub source: String,
    /// None when a session was only asked to continue.
    pub request: Option<Excerpt>,
    pub reply: Option<Excerpt>,
    pub end: Phase,
    /// Some of this turn's text was shortened or omitted.
    pub shortened: bool,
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
    /// The turns of the task, oldest first. A 0.4.0 note has none.
    #[serde(default)]
    pub log: Vec<Turn>,
    /// Older turns removed to stay within the limit.
    #[serde(default)]
    pub dropped: usize,
    /// The number of the first turn in `log` if older ones went before it. 0 if
    /// not known, because 0.5.0 drops this field.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub first: usize,
    /// One for each session, the latest last. Empty unless the project opted in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcripts: Vec<Pointer>,
    /// Every session that was ever on this task. Its trail has entries for it
    /// after the session has moved on and the log has dropped its turns.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub sessions: BTreeSet<String>,
    /// Marks this note's tool calls in the trails of its sessions and names the
    /// file with all its turns. The handle can change and a task ID outlives
    /// its history.
    #[serde(default)]
    pub trail: Option<String>,
    /// Edited files that a checkpoint did not name. As metadata of the
    /// checkpoint they outlive the text of the note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traced: Option<Traced>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A note whose text is gone, so its turns and tool calls must go too.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Gone {
    pub project: String,
    pub note: String,
    pub sources: BTreeSet<String>,
    /// The note that has taken over its turns and gets its tool calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into: Option<String>,
}

impl Note {
    fn expire(&mut self) {
        self.request = None;
        self.previous_request = None;
        self.answer = None;
        self.log.clear();
        self.dropped = 0;
        self.first = 0;
        self.transcripts.clear();
        self.trail = None;
    }

    /// Brain 0.4.0 kept one request and no history. That request is the oldest
    /// one known, so the ones that follow must not take its place.
    fn seed(&mut self) {
        if self.log.is_empty()
            && self.dropped == 0
            && let (Some(request), Some(source)) = (&self.request, &self.source)
        {
            self.log.push(Turn {
                at: self.updated,
                source: self.requested_by.as_ref().unwrap_or(source).clone(),
                request: Some(request.clone()),
                reply: self.answer.clone(),
                end: self.phase,
                shortened: self.limited || self.partial,
            });
        }
    }

    pub fn live(&self, now: i64) -> bool {
        (0..NOTE_LIFETIME).contains(&now.saturating_sub(self.updated))
    }

    /// The sessions known from the note itself. A 0.4.0 note has no list.
    pub fn sources(&self) -> BTreeSet<String> {
        let named = self.source.iter().chain(&self.requested_by);
        named
            .chain(&self.sessions)
            .chain(self.log.iter().map(|t| &t.source))
            .cloned()
            .collect()
    }

    /// Nothing but what this one session was told and did since then.
    fn only(&self, source: &str, since: i64) -> bool {
        !self.conflict
            && self.dropped == 0
            && self.sources().iter().all(|s| s == source)
            && !self.log.is_empty()
            && self.log.iter().all(|t| t.at >= since)
    }

    /// Put this note's turns after those of the task they are about.
    pub fn continues(&mut self, mut previous: Self) {
        let asked = self.log.iter().filter(|t| t.request.is_some()).count();
        self.conflict = previous.conflict;
        previous.log.append(&mut self.log);
        self.log = previous.log;
        self.dropped = previous.dropped;
        self.first = previous.first;
        previous
            .transcripts
            .retain(|t| self.transcripts.iter().all(|own| own.source != t.source));
        previous.transcripts.append(&mut self.transcripts);
        self.transcripts = previous.transcripts;
        self.sessions.append(&mut previous.sessions);
        self.trail = previous.trail;
        self.traced = previous.traced;
        let depends_on_prior = self.request.as_deref().is_some_and(|r| {
            let reply = r.trim_end_matches(['.', '!']).to_ascii_lowercase();
            DEPENDENT_REPLIES.contains(&reply.as_str())
        });
        // Only the first request after it can leave the previous one open.
        if asked == 1 && (previous.phase.unresolved() || depends_on_prior) {
            // Keep a separate, clearly labeled prior request. "Yes" is
            // not enough evidence to infer an action.
            self.limited = true;
            self.partial = true;
            self.previous_request = previous.request.or(previous.previous_request);
        }
    }

    pub fn gone(&self, project: &str) -> Option<Gone> {
        Some(Gone {
            project: project.into(),
            note: self.trail.clone()?,
            sources: self.sources(),
            into: None,
        })
    }

    /// Record how a turn ended. A reply answers the last request only if the same
    /// session received that request and it is still open, or if `repeat` says
    /// that it replaces its own earlier reply. Anything else is a session that
    /// carried on, and must not look like the answer to someone else's turn.
    pub fn finish(&mut self, now: i64, source: &str, repeat: bool, shortened: bool) {
        let (reply, end) = (self.answer.clone(), self.phase);
        if let Some(turn) = self.log.last_mut()
            && turn.source == source
            && (repeat || turn.end == Phase::Pending)
        {
            turn.reply = reply;
            turn.end = end;
            turn.shortened |= shortened;
        } else {
            self.log.push(Turn {
                at: now,
                source: source.into(),
                request: None,
                reply,
                end,
                shortened,
            });
        }
    }

    /// The first request states the goal, so keep it and drop the oldest others.
    /// The stored size counts, or many one-word turns would escape the limit.
    fn trim(&mut self) -> Result<()> {
        let mut sizes = Vec::new();
        for turn in &self.log {
            // Each entry comes with a comma or a bracket.
            sizes.push(serde_json::to_string(turn)?.len() + 1);
        }
        while sizes.iter().sum::<usize>() >= LOG_LIMIT && sizes.len() > 2 {
            let first = self.log.first();
            let oldest = usize::from(first.is_some_and(|t| t.request.is_some()));
            sizes.remove(oldest);
            self.log.remove(oldest);
            self.dropped += 1;
            if oldest == 0 {
                self.first = self.dropped + 1;
            }
        }
        Ok(())
    }

    /// The goal as the user stated it, and whether its turn was shortened.
    pub fn first_request(&self) -> Option<(&Excerpt, bool)> {
        self.log
            .iter()
            .find_map(|t| Some((t.request.as_ref()?, t.shortened)))
    }

    /// Every turn ever taken, also those that the note no longer has.
    pub fn turns(&self) -> usize {
        self.log.len() + self.dropped
    }

    /// The turns of the note with their numbers. All but the first are the latest.
    pub fn numbered(&self) -> impl Iterator<Item = (usize, &Turn)> {
        let pinned = self.log.first().is_some_and(|t| t.request.is_some());
        let turns = self.log.iter().enumerate();
        turns.map(move |(i, t)| match i {
            0 if pinned => (self.first.max(1), t),
            i => (i + 1 + self.dropped, t),
        })
    }

    pub fn id(&mut self) -> Result<String> {
        if self.trail.is_none() {
            self.trail = Some(nonce()?[..16].into());
        }
        Ok(self.trail.clone().unwrap_or_default())
    }

    pub fn save(&mut self, tx: &Transaction, p: &Project, handle: &str, now: i64) -> Result<()> {
        self.trim()?;
        self.version = nonce()?;
        self.id()?;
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
    if !note.live(now) {
        if handle.starts_with('@') {
            return Ok(None);
        }
        note.expire();
    }
    note.seed();
    Ok(Some(note))
}

/// Limit cleanup on the synchronous hook path. Expired prose on disk is never
/// returned, even while a backlog of expired rows awaits physical cleanup.
/// Returns the notes whose tool calls the caller has to delete.
pub(super) fn cleanup(tx: &Transaction, now: i64) -> Result<Vec<Gone>> {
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
    let mut gone = Vec::new();
    for (project, handle, data) in rows {
        gone.extend(expire(tx, &project, &handle, &data)?);
    }
    Ok(gone)
}

/// The same for the one note an event is about, however many others wait. A
/// reader does not see what it has beside the journal any more.
pub(super) fn retire(
    tx: &Transaction,
    p: &Project,
    handle: &str,
    now: i64,
) -> Result<Option<Gone>> {
    let row = tx.query_row(
        "SELECT data FROM handoffs WHERE project=?1 AND handle=?2 AND updated>0",
        params![p.key(), handle],
        |r| r.get::<_, String>(0),
    );
    let Some(data) = row.optional()? else {
        return Ok(None);
    };
    if serde_json::from_str::<Note>(&data)?.live(now) {
        return Ok(None);
    }
    expire(tx, p.key(), handle, &data)
}

fn expire(tx: &Transaction, project: &str, handle: &str, data: &str) -> Result<Option<Gone>> {
    let mut gone = None;
    if let Ok(old) = serde_json::from_str::<Note>(data) {
        Session::unpoint(tx, project, handle, &old.sources())?;
        gone = old.gone(project);
    }
    if handle.starts_with('@') {
        tx.execute(
            "DELETE FROM handoffs WHERE project=?1 AND handle=?2",
            params![project, handle],
        )?;
    } else {
        // A tombstone must survive expiry. Deleting the invalidation would
        // let an old, now contradicted, checkpoint look current again.
        let mut note: Note = serde_json::from_str(data)?;
        note.expire();
        tx.execute(
            "UPDATE handoffs SET updated=0,data=?3 WHERE project=?1 AND handle=?2",
            params![project, handle, serde_json::to_string(&note)?],
        )?;
    }
    Ok(gone)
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

/// One entry of a menu, which its reference opens like a direct offer.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Choice {
    pub digest: String,
    pub handle: String,
    pub selection: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Menu {
    pub shown: i64,
    /// When it was shown, or the latest prompt since. That can be the answer.
    pub asked: i64,
    pub choices: Vec<Choice>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Session {
    pub armed: bool,
    #[serde(default)]
    pub reminded: bool,
    pub link: Option<Binding>,
    pub offer: Option<Offer>,
    /// Unlike an offer it outlives the turn, because the user has to answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu: Option<Menu>,
    pub turn: Option<String>,
    pub awaiting: bool,
    pub ambiguous: bool,
    pub native_id: Option<String>,
    pub recent: Vec<String>,
    /// Kept here until the session has a task to put it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<Pointer>,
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

    /// Remember this session in the note it opened. A lookup does not change
    /// what the note says, so it keeps its version and its time of expiry.
    pub fn join(&self, tx: &Transaction, p: &Project, source: &str, now: i64) -> Result<()> {
        let Some(link) = &self.link else {
            return Ok(());
        };
        if let Some(mut note) = Note::read(tx, p, &link.handle, now)?
            && note.live(now)
            && note.sessions.insert(source.into())
        {
            tx.execute(
                "UPDATE handoffs SET data=?3 WHERE project=?1 AND handle=?2",
                params![p.key(), link.handle, serde_json::to_string(&note)?],
            )?;
        }
        Ok(())
    }

    /// Erase the transcript pointers of a note that is gone from the sessions
    /// that are still on it or on nothing. One on another task keeps its own.
    pub fn unpoint(
        tx: &Transaction,
        project: &str,
        handle: &str,
        sources: &BTreeSet<String>,
    ) -> Result<()> {
        let mut clear = tx.prepare(
            "UPDATE session_links SET data=json_remove(data,'$.transcript')
                WHERE project=?1 AND source=?2 AND offer IS NULL
                AND coalesce(json_extract(data,'$.link.handle'),?3)=?3",
        )?;
        for source in sources {
            clear.execute(params![project, source, handle])?;
        }
        Ok(())
    }

    pub fn clear_task(tx: &Transaction, p: &Project, handle: &str) -> Result<()> {
        tx.execute(
            "DELETE FROM session_links WHERE project=?1 AND json_extract(data,'$.link.handle')=?2",
            params![p.key(), handle],
        )?;
        Ok(())
    }

    /// The task and the selection behind a reference this session was given.
    pub fn offered(&self, reference: &str, now: i64) -> Option<(Option<&str>, &str)> {
        let key = digest(reference);
        let fresh = |since: i64| (0..OFFER_LIFETIME).contains(&now.saturating_sub(since));
        if let Some(o) = &self.offer {
            return (o.digest == key && fresh(o.created))
                .then_some((o.explicit.as_deref(), &o.selection));
        }
        let menu = self.menu.as_ref().filter(|m| fresh(m.asked))?;
        let choice = menu.choices.iter().find(|c| c.digest == key)?;
        Some((Some(&choice.handle), &choice.selection))
    }

    /// The user answered a menu, which began a note of its own. If it holds
    /// nothing else, it becomes the latest part of the chosen task.
    pub fn fold(
        &self,
        (tx, store, files): (&Transaction, &Store, &mut Files),
        p: &Project,
        source: &str,
        shown: i64,
        (task, chosen): (&str, Note),
        now: i64,
    ) -> Result<Option<Note>> {
        let draft = self.link.as_ref().filter(|l| l.handle.starts_with('@'));
        let Some(link) = draft.filter(|l| l.handle != task) else {
            return Ok(None);
        };
        let answer = Note::read(tx, p, &link.handle, now)?;
        let Some(mut note) = answer.filter(|n| n.version == link.version && n.only(source, shown))
        else {
            return Ok(None);
        };
        let turns = history::turns(store, p, &note);
        let gone = note.gone(p.key());
        let earlier = chosen.turns();
        let first = chosen.first_request().map(|(r, _)| r);
        let before = chosen.request.clone().filter(|r| Some(r) != first);
        note.continues(chosen);
        // "The second one" says less about the task than what it follows.
        note.previous_request = note.previous_request.or(before);
        let turns = turns.into_iter().map(|mut told| {
            told.n += earlier;
            (told.n, told)
        });
        let event = (history::Event::None, now, None);
        files.delete(retire(tx, p, task, now)?);
        history::record((store, files), p, &mut note, event, turns.collect())?;
        note.save(tx, p, task, now)?;
        remove_draft(tx, p, &link.handle)?;
        files.delete(gone.map(|gone| Gone {
            into: note.trail.clone(),
            ..gone
        }));
        Ok(Some(note))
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
