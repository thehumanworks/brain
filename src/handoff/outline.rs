//! Reads of a task's whole history. One read has a fixed size, and whatever it
//! leaves out comes with the command that prints it, so that a reader never has
//! to compose one. Superseded next steps stay out of all of them. A reader has to
//! pin a revision to see one.
use super::{
    history::{Story, Told, after},
    trail::{Did, Trail},
    view::command,
};
use crate::{
    journal::Checkpoint,
    policy::{HISTORY_NOTE, OUTLINE_TEXT, SEARCH_HITS, SNIPPET_LIMIT, TIMELINE_LIMIT},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

/// Below this the start of a text says nothing.
const SHORTEST: usize = 40;
/// The fewest turns that share one entry.
const RANGE: usize = 10;

pub(super) struct Reader<'a> {
    pub store: &'a Store,
    pub task: &'a str,
    pub trail: &'a Trail,
    pub story: Story,
    pub saves: &'a [Checkpoint],
}

/// How much an outline shows.
#[derive(Clone, Copy)]
struct Level {
    /// From this turn on everything is shown.
    recent: usize,
    width: usize,
    /// For the texts of a checkpoint.
    saved: usize,
    /// How many of the oldest turns share entries, and how many share one.
    grouped: usize,
    size: usize,
    /// So many of the latest checkpoints have an entry of their own.
    saves: usize,
}

/// Part of a history. `skip` leaves out what an earlier read of the first turn
/// has shown already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    from: usize,
    skip: usize,
    to: usize,
}

impl Range {
    /// `7`, `7-12`, or `7+40-12`, which starts after 40 entries of turn 7.
    pub fn parse(text: &str) -> Result<Self> {
        let number = |s: &str| s.parse::<usize>().ok();
        let (first, to) = match text.split_once('-') {
            Some((first, to)) => (first, Some(to)),
            None => (text, None),
        };
        let (from, skip) = first.split_once('+').unwrap_or((first, "0"));
        let range = (|| {
            let from = number(from)?;
            Some(Self {
                from,
                skip: number(skip)?,
                to: to.map_or(Some(from), number)?,
            })
        })();
        range
            .filter(|r| r.from <= r.to)
            .with_context(|| format!("--turns takes a number or a range such as 13-24, not {text}"))
    }

    fn text(self) -> String {
        let Self { from, skip, to } = self;
        let mut text = from.to_string();
        if skip > 0 {
            text += &format!("+{skip}");
        }
        if to > from {
            text += &format!("-{to}");
        }
        text
    }
}

fn size(value: &Value) -> usize {
    value.to_string().len() + 1
}

fn fits(out: &Value) -> bool {
    size(out) <= TIMELINE_LIMIT
}

/// The start of a text, and whether that is not all of it.
fn brief(text: &str, width: usize) -> (String, bool) {
    match text.char_indices().nth(width) {
        Some((end, _)) => (format!("{}…", &text[..end]), true),
        None => (text.into(), false),
    }
}

/// The first names that fit, and how many more there are.
fn some<'a>(
    names: impl Iterator<Item = &'a str>,
    more: usize,
    width: usize,
) -> (Vec<&'a str>, usize) {
    let mut room = width;
    let mut seen = HashSet::new();
    let all: Vec<_> = names.filter(|name| seen.insert(*name)).collect();
    let fit = |name: &&&str| {
        let fits = name.len() <= room;
        room = room.saturating_sub(name.len());
        fits
    };
    let shown: Vec<_> = all.iter().take_while(fit).copied().collect();
    let more = more + all.len() - shown.len();
    (shown, more)
}

/// Counts and names, left out where there is nothing to say.
fn counted(out: &mut Value, numbers: &[(&str, usize)], files: &[&str]) {
    for (key, n) in numbers {
        if *n > 0 {
            out[key] = json!(n);
        }
    }
    if !files.is_empty() {
        out["files"] = json!(files);
    }
}

fn turn(told: &Told) -> Value {
    let t = &told.turn;
    let mut entry = json!({"type":"turn","at":t.at,"source":t.source,"request":t.request,
        "reply":t.reply,"end":t.end,"shortened":t.shortened});
    if t.request.is_none() {
        // The session was only asked to continue.
        entry.as_object_mut().unwrap().remove("request");
    }
    entry
}

fn save(c: &Checkpoint) -> Value {
    json!({"type":"checkpoint","at":c.recorded_at,"revision":c.revision,
        "status":c.status,"progress":c.progress,"evidence":c.evidence,"source":c.source})
}

fn at(entry: &Value) -> i64 {
    entry["at"].as_i64().unwrap_or_default()
}

/// Turns nobody can read any more.
fn gap(first: usize, last: usize) -> Value {
    let turns = Range {
        from: first,
        skip: 0,
        to: last,
    };
    json!({"type":"dropped","turns":turns.text(),"count":last + 1 - first})
}

impl Reader<'_> {
    fn read(&self, range: Range) -> Option<String> {
        command(
            self.store,
            &["resume", self.task, "--turns", &range.text(), "--json"],
        )
    }

    /// A field that names the command for these turns, unless the path of the
    /// journal cannot be shown.
    fn point(&self, entry: &mut Value, key: &str, from: usize, to: usize) {
        let range = Range { from, skip: 0, to };
        if let Some(command) = self.read(range) {
            entry[key] = json!(command);
        }
    }

    /// Everything Brain still has about the task, in time order.
    fn whole(&self) -> Vec<Value> {
        let turns = self.story.turns.iter().enumerate().map(|(i, told)| {
            let mut entry = turn(told);
            if let Some(did) = self.story.digest(i) {
                entry["did"] = json!(did);
            }
            entry
        });
        let calls = (0..self.trail.len()).map(|i| self.trail.entry(i).1);
        let saves = self.saves.iter().map(save);
        let mut all: Vec<_> = turns.chain(saves).chain(calls).collect();
        all.sort_by_key(at);
        all
    }

    /// `out` describes the task. The whole history if it fits, or an outline.
    pub fn timeline(&self, mut out: Value, transcript: Option<String>) -> Result<Value> {
        out["timeline"] = json!(self.whole());
        out["dropped"] = json!(self.story.dropped());
        if let Some(command) = transcript {
            out["transcript"] = json!(command);
        }
        if fits(&out) {
            return Ok(out);
        }
        out["outline"] = json!(true);
        let count = self.story.turns.len();
        // The first and the last turn are always whole.
        let last = count.saturating_sub(1).max(1);
        // An entry of its own for every turn is worth more than one more turn in
        // full, so old turns share entries only when nothing else is left.
        for (share, grouped) in [
            (2, false),
            (4, false),
            (8, false),
            (4, true),
            (usize::MAX, true),
        ] {
            let mut room = TIMELINE_LIMIT / share;
            let mut recent = last;
            for i in (1..count).rev() {
                room = room.saturating_sub(size(&self.full(i)));
                if room == 0 {
                    break;
                }
                recent = i;
            }
            let mut out = out.clone();
            if let Some(entries) = self.fit(&mut out, recent, grouped) {
                out["timeline"] = json!(entries);
                return Ok(out);
            }
        }
        anyhow::bail!("cannot fit the outline of {} safely", self.task)
    }

    /// The most detailed outline that fits, with these turns in full.
    fn fit(&self, out: &mut Value, recent: usize, grouped: bool) -> Option<Vec<Value>> {
        self.no_repeats(out, recent);
        out["timeline"] = json!([]);
        let room = TIMELINE_LIMIT.checked_sub(size(out))?;
        let build = |level: Level| {
            let entries = self.outline(level);
            (entries.iter().map(size).sum::<usize>() <= room).then_some(entries)
        };
        let mut level = Level {
            recent,
            width: SHORTEST,
            saved: usize::MAX,
            grouped: 0,
            size: RANGE,
            saves: usize::MAX,
        };
        if !grouped {
            let mut widths = (SHORTEST..=OUTLINE_TEXT).rev().step_by(20);
            return widths.find_map(|width| build(Level { width, ..level }));
        }
        // The author's own summaries are cut only after the turns around them.
        let half = |n: &usize| Some(n / 2).filter(|n| *n > 0);
        let fewer = std::iter::successors(Some(self.saves.len()), half);
        let all = [usize::MAX, OUTLINE_TEXT].map(|width| (width, usize::MAX));
        for (saved, saves) in all.into_iter().chain(fewer.map(|n| (SHORTEST, n))) {
            (level.saved, level.saves) = (saved, saves);
            let old = recent.saturating_sub(1);
            for doubled in 0.. {
                level.size = RANGE << doubled;
                let groups = old.div_ceil(level.size);
                let with = |n: usize| {
                    let grouped = (n * level.size).min(old);
                    build(Level { grouped, ..level })
                };
                if let Some(mut best) = with(groups) {
                    // As few of them as it takes.
                    let (mut low, mut high) = (0, groups);
                    while low < high {
                        let n = (low + high) / 2;
                        match with(n) {
                            Some(entries) => (best, high) = (entries, n),
                            None => low = n + 1,
                        }
                    }
                    return Some(best);
                }
                if groups <= 1 {
                    break;
                }
            }
        }
        None
    }

    /// The description of the task repeats texts that the outline has in full.
    fn no_repeats(&self, out: &mut Value, recent: usize) {
        let turns = self.story.turns.iter().enumerate();
        let full = turns.filter(|(i, _)| *i == 0 || *i >= recent);
        let texts: HashSet<&str> = full
            .flat_map(|(_, t)| t.turn.request.iter().chain(&t.turn.reply))
            .map(|text| &**text)
            .collect();
        for field in [
            "first_request",
            "latest_request",
            "previous_request",
            "reported_reply",
        ] {
            if out[field].as_str().is_some_and(|t| texts.contains(t)) {
                out.as_object_mut().unwrap().remove(field);
            }
        }
    }

    fn outline(&self, level: Level) -> Vec<Value> {
        let turns = &self.story.turns;
        let mut all = self.follows(0, level);
        let mut next = 1;
        let mut i = 0;
        while i < turns.len() {
            let n = turns[i].n;
            let before = (n > next).then(|| gap(next, n - 1));
            if (1..=level.grouped).contains(&i) {
                let end = (i + level.size).min(level.grouped + 1);
                all.extend(before);
                all.push(self.range(i, end));
                next = turns[end - 1].n + 1;
                i = end;
                continue;
            }
            all.extend(before);
            if i == 0 || i >= level.recent {
                all.push(self.full(i));
            } else {
                all.push(self.short(i, level.width));
            }
            all.extend(self.follows(n, level));
            next = n + 1;
            i += 1;
        }
        if next <= self.story.total {
            all.push(gap(next, self.story.total));
        }
        all
    }

    /// A turn with all its text and the digest of what was done.
    fn full(&self, i: usize) -> Value {
        let told = &self.story.turns[i];
        let mut entry = turn(told);
        entry["turn"] = json!(told.n);
        if let Some(did) = told.did.as_ref().filter(|did| !did.is_empty()) {
            entry["did"] = json!(did);
            if did.shortened && self.story.digest(i).is_none() {
                self.point(&mut entry, "read", told.n, told.n);
            }
        }
        entry
    }

    fn short(&self, i: usize, width: usize) -> Value {
        let told = &self.story.turns[i];
        let t = &told.turn;
        let mut entry =
            json!({"type":"turn","turn":told.n,"at":t.at,"source":t.source,"end":t.end});
        let mut left_out = false;
        for (key, text) in [("request", &t.request), ("reply", &t.reply)] {
            if let Some(text) = text {
                let (text, cut) = brief(text, width);
                entry[key] = json!(text);
                left_out |= cut;
            }
        }
        if let Some(did) = &told.did {
            let names = did.files.iter().map(|f| &**f);
            let (files, more) = some(names, did.files_more, width);
            let numbers = [
                ("commands", did.commands),
                ("failed", did.failed),
                ("files_more", more),
            ];
            counted(&mut entry, &numbers, &files);
            if did.incomplete {
                entry["incomplete"] = json!(true);
            }
            left_out |= did.commands > 0 || more > did.files_more;
        }
        if left_out {
            self.point(&mut entry, "read", told.n, told.n);
        }
        entry
    }

    /// One entry for the turns from `i` up to `end`, with all that follows them.
    fn range(&self, i: usize, end: usize) -> Value {
        let turns = &self.story.turns[i..end];
        let (first, last) = (&turns[0], &turns[turns.len() - 1]);
        let (from, to) = (first.n, last.n);
        let range = Range { from, skip: 0, to };
        let mut entry = json!({"type":"range","turns":range.text(),"count":turns.len(),
            "from":first.turn.at,"to":last.turn.at});
        let did = || turns.iter().rev().filter_map(|t| t.did.as_ref());
        let names = did().flat_map(|d| d.files.iter().map(|f| &**f));
        let more = did().map(|d| d.files_more).sum();
        let (files, more) = some(names, more, 2 * SHORTEST);
        let loose = self.story.loose.iter();
        let loose = loose.filter(|(n, _)| (from..=to).contains(n)).count();
        let numbers = [
            ("commands", did().map(|d| d.commands).sum()),
            ("failed", did().map(|d| d.failed).sum()),
            ("files_more", more),
            ("checkpoints", self.saved(from, to).count()),
            ("between", loose),
        ];
        counted(&mut entry, &numbers, &files);
        self.point(&mut entry, "read", from, to);
        entry
    }

    /// Checkpoints saved during these turns or after them.
    fn saved(&self, from: usize, to: usize) -> impl Iterator<Item = &Checkpoint> {
        let turns = &self.story.turns;
        let inside = move |c: &&Checkpoint| (from..=to).contains(&after(turns, c.recorded_at));
        self.saves.iter().filter(inside)
    }

    /// What came after a turn and is not part of one.
    fn follows(&self, n: usize, level: Level) -> Vec<Value> {
        let mut all = Vec::new();
        let old = self.saves.len().saturating_sub(level.saves);
        let own = self.saves.get(old).map(|c| c.revision);
        let (own, merged): (Vec<_>, Vec<_>) = self
            .saved(n, n)
            .partition(|c| own.is_some_and(|own| c.revision >= own));
        if let (Some(first), Some(last)) = (merged.first(), merged.last()) {
            let mut entry = json!({"type":"checkpoints","at":first.recorded_at,"after":n,
                "revisions":format!("{}-{}", first.revision, last.revision),"count":merged.len()});
            self.point(&mut entry, "read", n, n);
            all.push(entry);
        }
        for c in own {
            let mut entry = save(c);
            entry["after"] = json!(n);
            let mut left_out = false;
            for key in ["progress", "evidence"] {
                let short = entry[key].as_str().map(|t| brief(t, level.saved));
                if let Some((text, true)) = short {
                    entry[key] = json!(text);
                    left_out = true;
                }
            }
            if left_out {
                self.point(&mut entry, "read", n, n);
            }
            all.push(entry);
        }
        for (source, did) in self.unreported(n) {
            let mut entry = json!({"type":"tools","after":n,"source":source,"did":did});
            if did.shortened {
                self.point(&mut entry, "read", n, n);
            }
            all.push(entry);
        }
        all
    }

    /// What each session did after this turn and in none that is on record.
    fn unreported(&self, n: usize) -> Vec<(String, Did)> {
        let mut calls: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (_, call) in self.story.loose.iter().filter(|(after, _)| *after == n) {
            let (source, _) = self.trail.when(*call);
            calls.entry(source.into()).or_default().push(*call);
        }
        let digest = |(source, calls): (String, Vec<usize>)| {
            // None of these belongs to a turn, so no other edit can be theirs.
            let did = self.trail.digest(&calls, &source, i64::MAX, |_, _| false);
            (source, did)
        };
        calls.into_iter().map(digest).collect()
    }

    /// Everything that belongs to one turn, the turn itself first.
    fn entries(&self, n: usize) -> Vec<Value> {
        let place = self.story.turns.iter().position(|t| t.n == n);
        let mut own = Vec::new();
        let head = place.map(|i| {
            let told = &self.story.turns[i];
            let mut entry = turn(told);
            entry["turn"] = json!(n);
            let [start, end] = &told.heads;
            if let Some(start) = start {
                entry["head"] = json!(start);
            }
            if let Some(end) = end.as_ref().filter(|end| Some(*end) != start.as_ref()) {
                entry["head_after"] = json!(end);
            }
            if let Some(did) = self.story.digest(i) {
                entry["did"] = json!(did);
            }
            own.extend(self.story.calls[i].iter().map(|c| self.trail.entry(*c).1));
            entry
        });
        let later = |mut entry: Value| {
            entry["after"] = json!(n);
            entry
        };
        own.extend(self.saved(n, n).map(save).map(later));
        let loose = self.story.loose.iter().filter(|(after, _)| *after == n);
        own.extend(loose.map(|(_, call)| later(self.trail.entry(*call).1)));
        own.sort_by_key(at);
        head.into_iter().chain(own).collect()
    }

    /// These turns with all their text and tool calls, or as many of them as fit
    /// and the command for the rest.
    pub fn turns(&self, range: Range) -> Result<Value> {
        let total = self.story.total;
        ensure!(
            range.from <= total,
            "{} has {total} turns, so there is no turn {}",
            self.task,
            range.from
        );
        let to = range.to.min(total);
        let mut out = json!({"task":self.task,"kind":"history","about":HISTORY_NOTE,"turns":total});
        // The longest command there can be.
        let longest = Range {
            from: total,
            skip: total.max(TIMELINE_LIMIT),
            to: total + 1,
        };
        out["rest"] = json!(self.read(longest));
        out["timeline"] = json!([]);
        let mut room = TIMELINE_LIMIT.saturating_sub(size(&out));
        let mut shown = Vec::new();
        let mut rest = None;
        let mut n = range.from;
        'all: while n <= to {
            let mut entries = self.entries(n);
            let mut last = n;
            if entries.is_empty() && n > 0 {
                let next = self.story.turns.iter().find(|t| t.n > n);
                last = next.map_or(to, |t| t.n - 1).min(to);
                entries = vec![gap(n, last)];
            }
            let skip = if n == range.from { range.skip } else { 0 };
            for (k, entry) in entries.into_iter().enumerate().skip(skip) {
                let size = size(&entry);
                if size > room {
                    rest = Some(Range {
                        from: n,
                        skip: k,
                        to,
                    });
                    break 'all;
                }
                room -= size;
                shown.push(entry);
            }
            n = last + 1;
        }
        out["timeline"] = json!(shown);
        match rest.and_then(|rest| self.read(rest)) {
            Some(command) => out["rest"] = json!(command),
            None => drop(out.as_object_mut().unwrap().remove("rest")),
        }
        Ok(out)
    }

    /// Every text a search looks at, in the order of the turns.
    fn texts(&self) -> Vec<Text<'_>> {
        let called = |n: usize, call: usize| {
            let (source, at) = self.trail.when(call);
            let texts = self.trail.text(call);
            texts.map(move |(place, text)| Text {
                n,
                at,
                source,
                place,
                text,
            })
        };
        let later = |n: usize| {
            let loose = self.story.loose.iter();
            let loose = loose.filter(move |(after, _)| *after == n);
            loose.flat_map(move |(_, call)| called(n, *call))
        };
        let mut all: Vec<_> = later(0).collect();
        for (i, told) in self.story.turns.iter().enumerate() {
            let text = |(place, text)| Text {
                n: told.n,
                at: told.turn.at,
                source: &told.turn.source,
                place,
                text,
            };
            let request = told.turn.request.iter().map(|t| ("request", &**t));
            let reply = told.turn.reply.iter().map(|t| ("reply", &**t));
            all.extend(request.chain(reply).map(text));
            // What was done can be in the trail, in the digest or in both.
            let calls = self.story.calls[i].iter();
            let live = calls.flat_map(|call| called(told.n, *call));
            let kept = told.did.iter().flat_map(|did| {
                let ran = did.ran.iter().map(|ran| ("command", &*ran.command));
                ran.chain(did.files.iter().map(|name| ("file", &**name)))
            });
            let mut seen = HashSet::new();
            let done = live.chain(kept.map(text)).chain(later(told.n));
            all.extend(done.filter(|t| seen.insert(t.text)));
        }
        all
    }

    /// Where this text occurs in what was asked, answered, run and edited.
    pub fn search(&self, text: &str) -> Result<Value> {
        let wanted = lower(text.trim());
        ensure!(!wanted.is_empty(), "--search needs some text");
        let mut hits = Vec::new();
        let mut unshown = Vec::new();
        for found in self.texts() {
            for snippet in snippets(found.text, &wanted) {
                if hits.len() == SEARCH_HITS {
                    unshown.push(found.n);
                    continue;
                }
                let mut hit = json!({"turn":found.n,"at":found.at,"source":found.source,
                    "in":found.place,"text":snippet});
                self.point(&mut hit, "read", found.n, found.n);
                hits.push(hit);
            }
        }
        let mut out = json!({"task":self.task,"kind":"search","about":HISTORY_NOTE,
            "turns":self.story.total,"hits":hits,"more":unshown.len()});
        if let (Some(first), Some(last)) = (unshown.first(), unshown.last()) {
            self.point(&mut out, "rest", *first, *last);
        }
        if self.story.dropped() > 0 {
            out["dropped"] = json!(self.story.dropped());
        }
        Ok(out)
    }
}

/// One text of the history and where it stands.
struct Text<'a> {
    n: usize,
    at: i64,
    source: &'a str,
    place: &'static str,
    text: &'a str,
}

/// Lower-case letters. Stored text has a space for every line break.
fn lower(text: &str) -> Vec<char> {
    let plain = |c: char| if c.is_whitespace() { ' ' } else { c };
    text.chars()
        .map(plain)
        .flat_map(char::to_lowercase)
        .collect()
}

/// The text around every hit. Hits that are close to each other share one.
fn snippets(text: &str, wanted: &[char]) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    // One letter can have a lower case of two.
    let mut letters = Vec::new();
    for (i, c) in chars.iter().enumerate() {
        letters.extend(c.to_lowercase().map(|c| (c, i)));
    }
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(hit) = letters[from..]
        .windows(wanted.len())
        .position(|w| w.iter().map(|(c, _)| c).eq(wanted))
    {
        let start = letters[from + hit].1;
        let end = letters[from + hit + wanted.len() - 1].1 + 1;
        // Both marks count, and a long search text is cut like any other.
        let room = SNIPPET_LIMIT - 2;
        let left = room.saturating_sub(end - start) / 2;
        let first = start
            .saturating_sub(left)
            .min(chars.len().saturating_sub(room));
        let last = (first + room).min(chars.len());
        let mut snippet: String = chars[first..last].iter().collect();
        if first > 0 {
            snippet.insert(0, '…');
        }
        if last < chars.len() {
            snippet.push('…');
        }
        found.push(snippet);
        let Some(next) = letters.iter().position(|(_, i)| *i >= last.max(end)) else {
            break;
        };
        from = next;
    }
    found
}
