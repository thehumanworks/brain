//! Every turn of a task, in a file beside the journal. The note keeps the first
//! turn and the latest ones and decides everything. This file only remembers
//! what the note has to drop, and what the agent did in each turn. It is written
//! under the journal lock, but a crash can separate the two, so writers and
//! readers compare it with the note. History only, nothing here permits an action.
use super::{
    files::Files,
    gate::Excerpt,
    records::{Note, Phase, Turn},
    sidecar::{self, append, beside, draft, full, older, same_file, swap},
    trail::{Did, Trail},
};
use crate::{
    policy::{HISTORY_LIMIT, LOG_LIMIT},
    project::Project,
    store::{Store, suffix},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Line {
    /// First line of a file that follows an older one, which has the turns
    /// before this number. Turns that have to stay are repeated after it.
    From(usize),
    Start {
        n: usize,
        at: i64,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<Excerpt>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        shortened: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<String>,
    },
    End {
        n: usize,
        /// None if Brain copied the turn from the note and was not there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
        end: Phase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<Excerpt>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        shortened: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        did: Option<Did>,
    },
    /// Another turn began and this one never ended. Its tool calls would go
    /// with the trail.
    Left { n: usize, did: Did },
}

/// One turn with what only this file knows about it.
#[derive(Clone, Debug)]
pub(super) struct Told {
    /// Counted from 1 when the turn began. It never changes.
    pub n: usize,
    pub turn: Turn,
    pub ended: Option<i64>,
    /// The commit at the start and at the end, if the hook had asked Git.
    pub heads: [Option<String>; 2],
    pub did: Option<Did>,
}

impl Told {
    fn bare(n: usize, turn: &Turn) -> Self {
        Self {
            n,
            turn: turn.clone(),
            ended: None,
            heads: [None, None],
            did: None,
        }
    }

    /// The same turn, however it ended.
    fn began_as(&self, turn: &Turn) -> bool {
        self.turn.at == turn.at
            && self.turn.source == turn.source
            && self.turn.request == turn.request
    }

    fn ended_as(&self, turn: &Turn) -> bool {
        self.turn.end == turn.end
            && self.turn.reply == turn.reply
            && self.turn.shortened == turn.shortened
    }

    fn closed(&self) -> bool {
        self.turn.end != Phase::Pending
    }

    fn start(&self) -> Line {
        Line::Start {
            n: self.n,
            at: self.turn.at,
            source: self.turn.source.clone(),
            request: self.turn.request.clone(),
            shortened: self.turn.shortened,
            head: self.heads[0].clone(),
        }
    }

    fn end(&self) -> Option<Line> {
        if !self.closed() {
            let did = self.did.clone()?;
            return Some(Line::Left { n: self.n, did });
        }
        Some(Line::End {
            n: self.n,
            at: self.ended,
            end: self.turn.end,
            reply: self.turn.reply.clone(),
            shortened: self.turn.shortened,
            head: self.heads[1].clone(),
            did: self.did.clone(),
        })
    }
}

/// Join the lines of each turn. A later one counts, because an earlier one can
/// come from an event that was never committed.
fn fold(lines: Vec<Line>) -> (BTreeMap<usize, Told>, Option<usize>) {
    let mut turns = BTreeMap::new();
    let mut from = None;
    for line in lines {
        match line {
            Line::From(n) => from = Some(n),
            Line::Start {
                n,
                at,
                source,
                request,
                shortened,
                head,
            } => {
                let turn = Turn {
                    at,
                    source,
                    request,
                    reply: None,
                    end: Phase::Pending,
                    shortened,
                };
                let mut told = Told::bare(n, &turn);
                told.heads[0] = head;
                turns.insert(n, told);
            }
            Line::End {
                n,
                at,
                end,
                reply,
                shortened,
                head,
                did,
            } => {
                if let Some(told) = turns.get_mut(&n) {
                    told.turn.end = end;
                    told.turn.reply = reply;
                    told.turn.shortened = shortened;
                    told.ended = at;
                    told.heads[1] = head;
                    told.did = did.or(told.did.take());
                }
            }
            Line::Left { n, did } => {
                if let Some(told) = turns.get_mut(&n) {
                    told.did = Some(did);
                }
            }
        }
    }
    (turns, from)
}

/// The latest turns of the current file, and the number from which on it shows
/// every turn it has. Reading all of a full file would slow down each hook.
fn tail(path: &Path) -> (BTreeMap<usize, Told>, usize) {
    for window in [LOG_LIMIT as u64, u64::MAX] {
        let Some(mut file) = sidecar::reader(path) else {
            break;
        };
        let size = file.metadata().map_or(0, |m| m.len());
        let whole = size <= window;
        if !whole && file.seek(SeekFrom::Start(size - window)).is_err() {
            break;
        }
        let (turns, from) = fold(sidecar::parse(file.take(HISTORY_LIMIT as u64)));
        let first = turns.keys().next().copied();
        if whole || first.is_some() {
            let start = if whole { from } else { first };
            return (turns, start.unwrap_or(0));
        }
    }
    (BTreeMap::new(), 0)
}

/// Both files, without the journal lock. A writer can swap them meanwhile.
fn read(path: &Path) -> BTreeMap<usize, Told> {
    let mut lines = Vec::new();
    for _ in 0..5 {
        let Some(file) = sidecar::reader(path) else {
            // Without hard links a rotation leaves a moment with no current file.
            lines = sidecar::lines(&older(path), HISTORY_LIMIT);
            if lines.is_empty() {
                break;
            }
            continue;
        };
        lines = if same_file(&file, &older(path)) {
            Vec::new()
        } else {
            sidecar::lines(&older(path), HISTORY_LIMIT)
        };
        let Ok(held) = file.try_clone() else { break };
        lines.extend(sidecar::parse(file.take(2 * HISTORY_LIMIT as u64)));
        if same_file(&held, path) {
            break;
        }
    }
    fold(lines).0
}

/// What happened to the last turn of the note.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Event {
    Began,
    Ended,
    /// Nothing, but the file may lack turns that the note has.
    None,
}

/// Bring the file up to the note. Call it under the journal lock and before the
/// note drops turns to stay within its own limit. `carried` are turns from
/// another file. Nothing here can fail a capture. What could not be written is
/// added later, for as long as the note has it.
pub(super) fn record(
    (store, files): (&Store, &mut Files),
    p: &Project,
    note: &mut Note,
    (event, time, head): (Event, i64, Option<&str>),
    mut carried: BTreeMap<usize, Told>,
) -> Result<()> {
    if note.log.is_empty() {
        return Ok(());
    }
    let id = note.id()?;
    let path = store.history_of(p.key(), &id);
    let (known, from) = tail(&path);
    let last = note.turns();
    // An event adds one turn at most, unless they come from another file.
    let settled = last - carried.len().max(1).min(last);
    let mut turns = Vec::new();
    for (n, turn) in note.numbered() {
        let n = place(&known, n, turn);
        if n < from {
            continue;
        }
        let earlier = carried.remove(&n).or_else(|| known.get(&n).cloned());
        let mut told = earlier
            .filter(|t| t.began_as(turn))
            .unwrap_or_else(|| Told::bare(n, turn));
        told.turn = turn.clone();
        if n == last && event == Event::Ended {
            told.ended = Some(time);
            told.heads[1] = head.map(str::to_owned);
            told.did = None;
        } else if n == last && event == Event::Began {
            told.heads[0] = head.map(str::to_owned);
        }
        turns.push(told);
    }
    // The last turn is still open, or its end is what this event reports.
    let due = |t: &Told| t.did.is_none() && (t.n < last || t.closed());
    let fresh: Vec<_> = (0..turns.len()).filter(|i| due(&turns[*i])).collect();
    if !fresh.is_empty() {
        let sources: BTreeSet<_> = fresh
            .iter()
            .map(|i| turns[*i].turn.source.clone())
            .collect();
        let trail = Trail::load(store, p, &sources, &id);
        let work = Work::of(&turns, &trail);
        let digests: Vec<_> = fresh
            .iter()
            .map(|i| work.digest(&turns, *i, &trail))
            .collect();
        for (i, did) in fresh.iter().zip(digests) {
            turns[*i].did = Some(did);
        }
    }
    let mut lines = Vec::new();
    for (i, told) in turns.iter().enumerate() {
        let before = known.get(&told.n).filter(|k| k.began_as(&told.turn));
        // Only a new start can take back an end that was never committed.
        let before = before.filter(|k| told.closed() || !k.closed());
        if before.is_none() {
            lines.push(told.start());
        }
        let same = before.is_some_and(|k| k.ended_as(&told.turn));
        if !same || fresh.contains(&i) {
            lines.extend(told.end());
        }
    }
    if !lines.is_empty() {
        if path.symlink_metadata().is_err() {
            files.begin(store, note.gone(p.key()));
        }
        // Without the file readers still have what the note keeps.
        let _ = add(&path, &lines, settled);
    }
    Ok(())
}

/// The number of a turn of the note. The first request it keeps may not have
/// been the first turn.
fn place(known: &BTreeMap<usize, Told>, n: usize, turn: &Turn) -> usize {
    let found = known.values().find(|t| n == 1 && t.began_as(turn));
    found.map_or(n, |t| t.n)
}

fn add(path: &Path, lines: &[Line], settled: usize) -> io::Result<()> {
    let file = append(path, true)?;
    if file.metadata()?.len() >= HISTORY_LIMIT as u64 {
        // It cannot be replaced, so nothing could keep it small.
        return Err(io::ErrorKind::StorageFull.into());
    }
    sidecar::write(&file, lines)?;
    if full(&file, HISTORY_LIMIT) {
        rotate(path, settled);
    }
    Ok(())
}

/// Start a new file and keep the full one as the older half, which drops the
/// oldest turns. The first request states the goal, so the new file repeats it.
/// It also repeats those from the last committed one on. Any after it may never be
/// committed, and then another turn gets the number. The one before an open turn
/// says when that began.
fn rotate(path: &Path, settled: usize) -> Option<()> {
    let (turns, _) = fold(sidecar::lines(path, HISTORY_LIMIT));
    let asked = turns.values().find(|t| t.turn.request.is_some());
    let first = asked.or_else(|| turns.values().next())?;
    let recent = settled.max(1);
    let mut lines = vec![Line::From(recent)];
    let last = turns.range(recent..).map(|(_, t)| t);
    for told in Some(first).filter(|t| t.n < recent).into_iter().chain(last) {
        lines.push(told.start());
        lines.extend(told.end());
    }
    swap(path, draft(path, &lines)?)
}

/// When the work of a turn began. One without a request is recorded at its end.
fn since(turns: &[Told], i: usize) -> i64 {
    let told = &turns[i];
    if told.turn.request.is_some() {
        return told.turn.at;
    }
    match i.checked_sub(1).map(|i| &turns[i]) {
        Some(before) if before.n + 1 == told.n => before.ended.unwrap_or(before.turn.at) + 1,
        _ if told.n == 1 => i64::MIN,
        // What came before it is not known.
        _ => told.turn.at,
    }
}

/// Moments in the order of the turns, which is not always that of time. Finds the
/// last one before another without looking at all of them.
#[derive(Default)]
struct Moments(Vec<i64>);

impl Moments {
    fn of(at: impl DoubleEndedIterator<Item = i64>) -> Self {
        // Each entry is the earliest from there on, so they only go up.
        let mut earliest = i64::MAX;
        let from_the_end = at.rev().map(|at| {
            earliest = earliest.min(at);
            earliest
        });
        let mut all: Vec<_> = from_the_end.collect();
        all.reverse();
        Self(all)
    }

    fn last(&self, at: i64) -> Option<usize> {
        self.0.partition_point(|t| *t <= at).checked_sub(1)
    }
}

/// The entries of the trail for each turn.
struct Work {
    calls: Vec<Vec<usize>>,
    edited: Vec<Vec<usize>>,
    /// The rest was done after a turn ended by a session that has not reported
    /// back, given with the number of that turn.
    loose: Vec<(usize, usize)>,
    starts: Moments,
}

impl Work {
    fn of(turns: &[Told], trail: &Trail) -> Self {
        let mut own: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, told) in turns.iter().enumerate() {
            own.entry(&told.turn.source).or_default().push(i);
        }
        let own: HashMap<_, _> = own
            .into_iter()
            .map(|(source, all)| {
                let began = Moments::of(all.iter().map(|i| since(turns, *i)));
                (source, (all, began))
            })
            .collect();
        // The turn a session was on at that moment, unless it had ended.
        let on = |source: &str, at: i64| {
            let (all, began) = own.get(source)?;
            let i = all[began.last(at)?];
            turns[i].ended.is_none_or(|end| at <= end).then_some(i)
        };
        let mut work = Self {
            calls: vec![Vec::new(); turns.len()],
            edited: vec![Vec::new(); turns.len()],
            loose: Vec::new(),
            starts: Moments::of(turns.iter().map(|t| t.turn.at)),
        };
        for call in 0..trail.len() {
            let (source, at) = trail.when(call);
            match on(source, at) {
                Some(i) => work.calls[i].push(call),
                None => work.loose.push((work.after(turns, at), call)),
            }
        }
        for (edit, (source, at)) in trail.edited().enumerate() {
            if let Some(i) = on(source, at) {
                work.edited[i].push(edit);
            }
        }
        work
    }

    /// The last turn that was on record at that moment.
    fn after(&self, turns: &[Told], at: i64) -> usize {
        self.starts.last(at).map_or(0, |i| turns[i].n)
    }

    fn digest(&self, turns: &[Told], i: usize, trail: &Trail) -> Did {
        let source = &turns[i].turn.source;
        trail.digest(&self.calls[i], &self.edited[i], source, since(turns, i))
    }
}

/// A whole task as a reader sees it.
#[derive(Default)]
pub(super) struct Story {
    /// In order. A number that is missing here was dropped.
    pub turns: Vec<Told>,
    /// The places in the trail of what was done in each turn.
    pub calls: Vec<Vec<usize>>,
    /// The number of a turn and the place of something done after it.
    pub loose: Vec<(usize, usize)>,
    /// Turns that did more than the trail still has.
    faded: Vec<bool>,
    /// Every turn that was ever taken.
    pub total: usize,
    starts: Moments,
}

impl Story {
    pub fn of(store: &Store, p: &Project, note: Option<&Note>, trail: &Trail) -> Self {
        let mut turns = note.map_or_else(Vec::new, |n| turns(store, p, n));
        let work = Work::of(&turns, trail);
        let mut faded = Vec::new();
        for i in 0..turns.len() {
            // What was kept at the end of a turn is all there is once the trail
            // has moved on.
            let live = work.digest(&turns, i, trail);
            let kept = turns[i].did.take();
            let calls = live.calls();
            // A call can end after its turn, so the trail wins if it knows as much.
            let whole = |k: &Did| calls >= k.calls() && !live.incomplete && !k.incomplete;
            let kept = kept.filter(|k| !whole(k));
            let did = kept.unwrap_or(live);
            faded.push(did.incomplete || calls < did.calls());
            turns[i].did = Some(did);
        }
        Self {
            turns,
            calls: work.calls,
            loose: work.loose,
            faded,
            total: note.map_or(0, Note::turns),
            starts: work.starts,
        }
    }

    /// The last turn that was on record at that moment.
    pub fn after(&self, at: i64) -> usize {
        self.starts.last(at).map_or(0, |i| self.turns[i].n)
    }

    pub fn dropped(&self) -> usize {
        self.total - self.turns.len()
    }

    /// The digest of a turn whose entries are not all there any more.
    pub fn digest(&self, i: usize) -> Option<&Did> {
        self.turns[i].did.as_ref().filter(|_| self.faded[i])
    }
}

/// The turns of a note. For those the note still has, its word counts.
pub(super) fn turns(store: &Store, p: &Project, note: &Note) -> Vec<Told> {
    let Some(id) = &note.trail else {
        return note.numbered().map(|(n, t)| Told::bare(n, t)).collect();
    };
    let mut turns = read(&store.history_of(p.key(), id));
    for (n, turn) in note.numbered() {
        let n = place(&turns, n, turn);
        match turns.get_mut(&n).filter(|t| t.began_as(turn)) {
            Some(told) => {
                if turn.end == Phase::Pending {
                    told.ended = None;
                }
                told.turn = turn.clone();
            }
            None => {
                turns.insert(n, Told::bare(n, turn));
            }
        }
    }
    let all = turns.into_values();
    all.filter(|t| (1..=note.turns()).contains(&t.n)).collect()
}

/// Every history of a project, deleted together with its notes.
pub(super) fn forget_all(store: &Store, project: &str) -> io::Result<()> {
    sidecar::remove_all(&store.history_prefix(project))
}

/// Keep the turns of a project but not what was done in them.
pub(super) fn forget_digests(store: &Store, project: &str) -> io::Result<()> {
    let prefix = store.history_prefix(project);
    let Some(dir) = prefix.parent() else {
        return Ok(());
    };
    for path in beside(dir, &prefix)? {
        if path.extension().is_some_and(|e| e == "gone") {
            // See files.rs. Another file still has to go.
            continue;
        }
        let kept = id(&prefix, &path).and_then(|(id, rest)| {
            matches!(rest, "" | ".old").then_some(())?;
            let mut lines: Vec<Line> = sidecar::lines(&path, HISTORY_LIMIT);
            lines.retain(|line| !matches!(line, Line::Left { .. }));
            for line in &mut lines {
                if let Line::End { did, .. } = line {
                    *did = None;
                }
            }
            draft(&suffix(&prefix, id), &lines)?.persist(&path).ok()
        });
        if kept.is_none() {
            // What a crash left behind, or a file that cannot be written.
            sidecar::unlink(path)?;
        }
    }
    Ok(())
}

/// The ID in the name of a file, and what follows it.
fn id<'a>(prefix: &Path, path: &'a Path) -> Option<(&'a str, &'a str)> {
    let prefix = prefix.file_name()?.to_str()?;
    let name = path.file_name()?.to_str()?.strip_prefix(prefix)?;
    name.split_at_checked(16)
}
