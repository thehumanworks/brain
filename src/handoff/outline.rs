//! Reads of a task's whole history. One read has a fixed size as printed, and
//! whatever it leaves out comes with the command that prints it, so that a reader
//! never has to compose one. Superseded next steps stay out of all of them. A
//! reader has to pin a revision to see one.
use super::{
    history::{Story, Told},
    trail::{Did, Trail},
    view::command,
};
use crate::{
    journal::Checkpoint,
    policy::{
        self, HISTORY_NOTE, OUTLINE_COMMAND, OUTLINE_FAILED, OUTLINE_FILES, OUTLINE_PAGES,
        OUTLINE_REPLY, OUTLINE_REQUESTS, OUTLINE_SLACK, SEARCH_NOTE, SEARCH_TURNS, SNIPPET_LIMIT,
        TIMELINE_LIMIT,
    },
    render::Form,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub(super) struct Reader<'a> {
    store: &'a Store,
    task: &'a str,
    trail: &'a Trail,
    story: Story,
    saves: &'a [Checkpoint],
    /// Checkpoints and calls that belong to no turn, by the turn before them. A
    /// long task has many of both, so they are sorted once.
    saved: BTreeMap<usize, Vec<usize>>,
    loose: BTreeMap<usize, Vec<usize>>,
    /// A short key for each session, the same on every page.
    keys: BTreeMap<String, usize>,
    /// How the read is printed, which decides how much fits.
    form: Form,
}

/// What an outline shows of a turn. The user's words are the last to go.
#[derive(Clone, Copy)]
struct Style {
    /// A long request keeps so many characters of its start and of its end.
    request: (usize, usize),
    /// The end of a reply is shown too.
    tail: bool,
}

const STYLES: [Style; 3] = [
    Style {
        request: OUTLINE_REQUESTS[0],
        tail: true,
    },
    Style {
        request: OUTLINE_REQUESTS[0],
        tail: false,
    },
    Style {
        request: OUTLINE_REQUESTS[1],
        tail: false,
    },
];

#[derive(Clone, Copy)]
enum View {
    Full,
    Outline(Style),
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

    /// Without what comes after it.
    fn until(self, rest: Option<Self>) -> Self {
        let to = rest.map_or(self.to, |rest| rest.from - usize::from(rest.skip == 0));
        Self { to, ..self }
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

/// The start and the end of a text, unless all of it fits.
fn ends(text: &str, first: usize, last: usize) -> (String, bool) {
    let count = text.chars().count();
    if count <= first + last + OUTLINE_SLACK {
        return (text.into(), false);
    }
    let place = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(at, _)| at);
    let (head, tail) = (&text[..place(first)], &text[place(count - last)..]);
    let left = count - first - last;
    let text = format!("{head} [… {left} characters …] {tail}");
    (text.trim_end().into(), true)
}

fn take(entry: &mut Value, key: &str) -> Option<Value> {
    entry.as_object_mut()?.shift_remove(key)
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

/// What was done, in short. Says whether anything is left out.
fn done(entry: &mut Value, did: &Did) -> bool {
    let names = did.files.iter().map(|f| &**f);
    let (files, more) = some(names, did.files_more, OUTLINE_FILES);
    for (key, n) in [("commands", did.commands), ("failures", did.failures)] {
        if n > 0 {
            entry[key] = json!(n);
        }
    }
    // A summary that had to leave something out has more of one than it lists.
    let mut left_out = did.commands > did.failed.len().min(OUTLINE_FAILED);
    let failed = &did.failed[did.failed.len().saturating_sub(OUTLINE_FAILED)..];
    let failed = failed.iter().map(|ran| {
        let mut ran = json!(ran);
        let command = ran["command"].as_str().unwrap_or_default();
        let (command, cut) = ends(command, OUTLINE_COMMAND, 0);
        ran["command"] = json!(command);
        left_out |= cut;
        ran
    });
    let failed: Vec<_> = failed.collect();
    if !failed.is_empty() {
        entry["failed"] = json!(failed);
    }
    if !files.is_empty() {
        entry["files"] = json!(files);
    }
    if more > 0 {
        entry["files_more"] = json!(more);
    }
    if did.incomplete {
        entry["incomplete"] = json!(true);
    }
    left_out | (more > 0)
}

impl<'a> Reader<'a> {
    pub fn new(
        (store, task, form): (&'a Store, &'a str, Form),
        trail: &'a Trail,
        story: Story,
        saves: &'a [Checkpoint],
    ) -> Self {
        let mut saved: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (i, c) in saves.iter().enumerate() {
            saved.entry(story.after(c.recorded_at)).or_default().push(i);
        }
        let mut loose: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (after, call) in &story.loose {
            loose.entry(*after).or_default().push(*call);
        }
        let sources = story.turns.iter().map(|t| &*t.turn.source);
        let sources = sources.chain(story.loose.iter().map(|(_, c)| trail.when(*c).0));
        let mut keys = BTreeMap::new();
        for source in sources.chain(saves.iter().filter_map(|c| c.source.as_deref())) {
            if !keys.contains_key(source) {
                keys.insert(source.to_owned(), keys.len() + 1);
            }
        }
        Self {
            store,
            task,
            trail,
            story,
            saves,
            saved,
            loose,
            keys,
            form,
        }
    }

    /// A command that prints more, in the way this read is printed: for an agent
    /// as JSON, for a person as text.
    fn command(&self, args: &[&str]) -> Option<String> {
        let mut all = vec!["resume", self.task];
        all.extend(args);
        if self.form == Form::Json {
            all.push("--json");
        }
        command(self.store, &all)
    }

    fn read(&self, view: View, range: Range) -> Option<String> {
        let range = range.text();
        match view {
            View::Full => self.command(&["--turns", &range]),
            View::Outline(_) => self.command(&["--timeline", "--turns", &range]),
        }
    }

    /// The command for one turn, unless the path of the journal cannot be shown.
    fn point(&self, entry: &mut Value, n: usize) {
        let range = Range {
            from: n,
            skip: 0,
            to: n,
        };
        if let Some(command) = self.read(View::Full, range) {
            entry["read"] = json!(command);
        }
    }

    fn fits(&self, out: &Value) -> bool {
        self.form.size(out) <= TIMELINE_LIMIT
    }

    /// Everything Brain still has about the task, in time order.
    fn whole(&self) -> Vec<Value> {
        let turns = self.story.turns.iter().enumerate().map(|(i, told)| {
            let mut entry = turn(told);
            entry["turn"] = json!(told.n);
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
    pub fn timeline(
        &self,
        mut out: Value,
        transcript: Option<String>,
        range: Option<Range>,
    ) -> Result<Value> {
        if range.is_none() {
            let mut whole = out.clone();
            whole["timeline"] = json!(self.whole());
            whole["dropped"] = json!(self.story.dropped());
            if let Some(command) = &transcript {
                whole["transcript"] = json!(command);
            }
            if self.fits(&whole) {
                return Ok(whole);
            }
        }
        if let Some(range) = &range {
            self.check(range)?;
        }
        // The outline has these, and the record all of them in full.
        for field in ["first_request", "previous_request", "reported_reply"] {
            take(&mut out, field);
        }
        out["dropped"] = json!(self.story.dropped());
        if let Some(command) = transcript {
            out["transcript"] = json!(command);
        }
        if let Some(command) = self.command(&[]) {
            out["record"] = json!(command);
        }
        if self.form.size(&out) > TIMELINE_LIMIT / 3 {
            // Only long names, in every list there is, get here.
            for field in [
                "files_edited",
                "files_from_trail",
                "files",
                "changed_files",
                "last_command",
            ] {
                take(&mut out, field);
            }
            out["truncated"] = json!(true);
        }
        let mut plans = STYLES.iter().map(|style| self.plan(&out, *style));
        let mut plan = plans.next().context("no style")?;
        for next in plans {
            if plan.pages.len() <= OUTLINE_PAGES {
                break;
            }
            plan = next;
        }
        let total = self.story.total;
        let view = View::Outline(plan.style);
        let range = range.map(|range| Range {
            to: range.to.min(total),
            ..range
        });
        // The command of the first page leads to the first page. With the shorter
        // header it would show what the second one shows again.
        let range = range.filter(|range| plan.pages.len() == 1 || *range != plan.pages[0]);
        let (page, wanted) = match range {
            None => (plan.first, plan.pages[0]),
            Some(range) => (self.page(range, view, &self.header()), range),
        };
        let next = page.rest.map(|rest| Range { to: total, ..rest });
        let next = next.or((wanted.to < total).then(|| Range {
            from: wanted.to + 1,
            skip: 0,
            to: total,
        }));
        let next = next.map(|next| {
            let rest = self.page(next, view, &self.header()).rest;
            next.until(rest)
        });
        Ok(self.finish(page, view, next))
    }

    /// What a page of the outline begins with, except for the first.
    fn header(&self) -> Value {
        json!({"task":self.task,"kind":"history","about":HISTORY_NOTE,"outline":true,
            "turns":self.story.total,"dropped":self.story.dropped()})
    }

    /// Divide the outline into pages. The list of them is on the first one and
    /// takes room there, so make it until it fits what was kept free for it.
    fn plan(&self, out: &Value, style: Style) -> Plan {
        let view = View::Outline(style);
        let mut commands: Vec<String> = Vec::new();
        let mut count = 0;
        loop {
            let header = |commands: &[String], count: usize| {
                let mut out = out.clone();
                if let Some(text) = out["latest_request"].as_str() {
                    let (first, last) = style.request;
                    let (text, cut) = ends(text, first, last);
                    out["latest_request"] = json!(text);
                    if cut {
                        out["latest_request_cut"] = json!(true);
                    }
                }
                out["outline"] = json!(true);
                out["page_count"] = json!(count);
                // A long path of the journal is in every one of them. Each page
                // names the next, so the list can go.
                let size: usize = commands.iter().map(|c| c.len() + 8).sum();
                if size <= TIMELINE_LIMIT / 8 && commands.len() == count {
                    out["pages"] = json!(commands);
                }
                let all = Range {
                    from: self.start(),
                    skip: 0,
                    to: self.story.total,
                };
                let commands = [
                    ("full", self.read(View::Full, all)),
                    ("search", self.command(&["--search", "TEXT"])),
                ];
                for (key, command) in commands {
                    if let Some(command) = command {
                        out[key] = json!(command);
                    }
                }
                out["search_covers"] = json!(SEARCH_NOTE);
                out
            };
            let reserved = header(&commands, count);
            let mut pages = Vec::new();
            let mut first = None;
            let mut next = Some(Range {
                from: self.start(),
                skip: 0,
                to: self.story.total,
            });
            while let Some(range) = next {
                let page = if pages.is_empty() {
                    self.page(range, view, &reserved)
                } else {
                    self.page(range, view, &self.header())
                };
                pages.push(range.until(page.rest));
                next = page.rest;
                first.get_or_insert(page);
            }
            commands = pages.iter().filter_map(|p| self.read(view, *p)).collect();
            count = pages.len();
            let mut out = header(&commands, count);
            if self.form.size(&out) <= self.form.size(&reserved)
                && let Some(mut first) = first
            {
                // The entries stay, or the second page would not begin after them.
                for key in ["rest", "rest_turns", "sources", "timeline"] {
                    if let Some(shown) = take(&mut first.out, key) {
                        out[key] = shown;
                    }
                }
                first.out = out;
                return Plan {
                    style,
                    first,
                    pages,
                };
            }
        }
    }

    /// The first number with anything under it.
    fn start(&self) -> usize {
        let early = self.entries(0, View::Full).is_empty();
        usize::from(early).min(self.story.total)
    }

    fn place(&self, n: usize) -> Option<usize> {
        self.story.turns.binary_search_by_key(&n, |t| t.n).ok()
    }

    fn follows(&self, n: usize) -> impl Iterator<Item = &Checkpoint> {
        self.saved
            .get(&n)
            .into_iter()
            .flatten()
            .map(|i| &self.saves[*i])
    }

    fn after(&self, n: usize) -> impl Iterator<Item = usize> {
        self.loose.get(&n).into_iter().flatten().copied()
    }

    /// What each session did after this turn and in none that is on record.
    fn unreported(&self, n: usize) -> Vec<(String, Did)> {
        let mut calls: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for call in self.after(n) {
            let (source, _) = self.trail.when(call);
            calls.entry(source.into()).or_default().push(call);
        }
        let digest = |(source, calls): (String, Vec<usize>)| {
            // None of these belongs to a turn, so no other edit can be theirs.
            let did = self.trail.digest(&calls, &[], &source, i64::MAX);
            (source, did)
        };
        calls.into_iter().map(digest).collect()
    }

    /// Everything that belongs to one turn, the turn itself first.
    fn full(&self, n: usize) -> Vec<Value> {
        let place = self.place(n);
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
        own.extend(self.follows(n).map(save).map(later));
        own.extend(self.after(n).map(|call| later(self.trail.entry(call).1)));
        own.sort_by_key(at);
        head.into_iter().chain(own).collect()
    }

    /// The same turn in short, with what the user said.
    fn short(&self, n: usize, style: Style) -> Vec<Value> {
        let head = self.place(n).map(|i| {
            let told = &self.story.turns[i];
            let t = &told.turn;
            let mut entry = json!({"type":"turn","turn":n,"at":t.at,"source":t.source,"end":t.end});
            let mut left_out = false;
            if let Some(request) = &t.request {
                let (first, last) = style.request;
                let (text, cut) = ends(request, first, last);
                entry["request"] = json!(text);
                left_out |= cut;
            }
            if let Some(reply) = &t.reply {
                let last = if style.tail { OUTLINE_REPLY } else { 0 };
                let (text, cut) = ends(reply, OUTLINE_REPLY, last);
                entry["reply"] = json!(text);
                left_out |= cut;
            }
            if t.shortened {
                entry["shortened"] = json!(true);
            }
            if let Some(did) = &told.did {
                left_out |= done(&mut entry, did);
            }
            if left_out {
                self.point(&mut entry, n);
            }
            entry
        });
        let saves = self.follows(n).map(|c| {
            let mut entry = save(c);
            entry["after"] = json!(n);
            entry
        });
        let tools = self.unreported(n).into_iter().map(|(source, did)| {
            let mut entry = json!({"type":"tools","after":n,"source":source});
            if done(&mut entry, &did) {
                self.point(&mut entry, n);
            }
            entry
        });
        head.into_iter().chain(saves).chain(tools).collect()
    }

    fn entries(&self, n: usize, view: View) -> Vec<Value> {
        match view {
            View::Full => self.full(n),
            View::Outline(style) => self.short(n, style),
        }
    }

    /// As many entries of these turns as fit after the header, and the range of
    /// the others.
    fn page(&self, range: Range, view: View, header: &Value) -> Page {
        let (total, to) = (self.story.total, range.to);
        let mut out = header.clone();
        // The longest command there can be.
        let longest = Range {
            from: total,
            skip: total.max(TIMELINE_LIMIT),
            to: total + 1,
        };
        out["rest"] = json!(self.read(view, longest));
        out["rest_turns"] = json!(longest.text());
        let none = BTreeMap::new();
        let keys = match view {
            View::Full => &none,
            View::Outline(_) => &self.keys,
        };
        let mut used = BTreeSet::new();
        if !keys.is_empty() {
            out["sources"] = json!({});
        }
        out["timeline"] = json!([]);
        let mut room = TIMELINE_LIMIT.saturating_sub(self.form.size(&out));
        let mut shown = Vec::new();
        let mut rest = None;
        let mut n = range.from;
        'all: while n <= to {
            let mut entries = self.entries(n, view);
            let mut last = n;
            if entries.is_empty() && n > 0 {
                let next = self.story.turns.iter().find(|t| t.n > n);
                last = next.map_or(to, |t| t.n - 1).min(to);
                entries = vec![gap(n, last)];
            }
            let skip = if n == range.from { range.skip } else { 0 };
            for (k, mut entry) in entries.into_iter().enumerate().skip(skip) {
                let mut size = 0;
                let mut named = None;
                if let Some(source) = entry["source"].as_str().map(String::from)
                    && let Some(key) = keys.get(&*source)
                {
                    take(&mut entry, "source");
                    entry["by"] = json!(format!("s{key}"));
                    if !used.contains(&(*key, source.clone())) {
                        // With its key, quotes and separators.
                        size += json!(source).to_string().len() + 16;
                        named = Some((*key, source));
                    }
                }
                size += self.form.entry(&entry);
                if size > room && shown.is_empty() {
                    // A long path of the journal is in every command and can take
                    // most of the page. Say at least what this is, and go on.
                    let known = ["type", "turn", "after", "at", "end", "revision"];
                    let fields = entry.as_object_mut().into_iter();
                    fields.for_each(|e| e.retain(|key, _| known.contains(&&**key)));
                    entry["truncated"] = json!(true);
                    size = self.form.entry(&entry);
                    named = None;
                }
                // Every page shows something, or the next one would be the same.
                if size > room && !shown.is_empty() {
                    rest = Some(Range {
                        from: n,
                        skip: k,
                        to,
                    });
                    break 'all;
                }
                room = room.saturating_sub(size);
                used.extend(named);
                shown.push(entry);
            }
            n = last + 1;
        }
        if !keys.is_empty() {
            let named = used.into_iter();
            out["sources"] = named.map(|(key, s)| (format!("s{key}"), s)).collect();
        }
        out["timeline"] = json!(shown);
        Page { out, rest }
    }

    /// `rest_turns` stays when the path of the journal cannot be in a command.
    fn finish(&self, page: Page, view: View, rest: Option<Range>) -> Value {
        let mut out = page.out;
        let command = rest.and_then(|rest| self.read(view, rest));
        for (key, value) in [("rest", command), ("rest_turns", rest.map(Range::text))] {
            match value {
                Some(value) => out[key] = json!(value),
                None => drop(take(&mut out, key)),
            }
        }
        out
    }

    fn check(&self, range: &Range) -> Result<()> {
        let total = self.story.total;
        ensure!(
            range.from <= total,
            "{} has {total} turns, so there is no turn {}",
            self.task,
            range.from
        );
        ensure!(
            range.to > 0 || !self.full(0).is_empty(),
            "nothing is on record from before the first turn of {}",
            self.task
        );
        Ok(())
    }

    /// These turns with all their text and tool calls, or as many of them as fit
    /// and the command for the rest.
    pub fn turns(&self, range: Range) -> Result<Value> {
        self.check(&range)?;
        let total = self.story.total;
        let to = range.to.min(total);
        let header = json!({"task":self.task,"kind":"history","about":HISTORY_NOTE,"turns":total});
        let page = self.page(Range { to, ..range }, View::Full, &header);
        let rest = page.rest;
        Ok(self.finish(page, View::Full, rest))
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
        let later = |n: usize| self.after(n).flat_map(move |call| called(n, call));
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
                let ran = did
                    .failed
                    .iter()
                    .chain(&did.last)
                    .map(|ran| ("command", &*ran.command));
                ran.chain(did.files.iter().map(|name| ("file", &**name)))
            });
            let mut seen = HashSet::new();
            let done = live.chain(kept.map(text)).chain(later(told.n));
            all.extend(done.filter(|t| seen.insert(t.text)));
        }
        all
    }

    /// Which turns have this text in what was asked, answered, run and edited.
    pub fn search(&self, text: &str, range: Option<Range>) -> Result<Value> {
        let wanted = lower(text.trim());
        ensure!(wanted.iter().any(|c| *c != ' '), "--search needs some text");
        if let Some(range) = &range {
            self.check(range)?;
            ensure!(range.skip == 0, "--search takes whole turns, such as 13-24");
        }
        let inside = |n: usize| range.is_none_or(|r| (r.from..=r.to).contains(&n));
        let mut hits: Vec<(Value, usize)> = Vec::new();
        let mut found_in = Vec::new();
        for found in self.texts() {
            if !inside(found.n) {
                continue;
            }
            for snippet in snippets(found.text, &wanted) {
                if found_in.last() == Some(&found.n) {
                    if let Some((_, places)) = hits.get_mut(found_in.len() - 1) {
                        *places += 1;
                    }
                    continue;
                }
                found_in.push(found.n);
                if hits.len() < SEARCH_TURNS {
                    let mut hit = json!({"turn":found.n,"at":found.at,"source":found.source,
                        "in":found.place,"text":snippet});
                    self.point(&mut hit, found.n);
                    hits.push((hit, 1));
                }
            }
        }
        let mut hits: Vec<_> = hits
            .into_iter()
            .map(|(mut hit, places)| {
                hit["places"] = json!(places);
                hit
            })
            .collect();
        let last = range.map_or(self.story.total, |r| r.to.min(self.story.total));
        loop {
            let unshown = &found_in[hits.len()..];
            let mut out = json!({"task":self.task,"kind":"search","about":HISTORY_NOTE,
                "turns":self.story.total,"hits":hits,"more_turns":unshown.len(),
                "not_searched":self.unsearched(inside)});
            if let Some(first) = unshown.first() {
                let range = Range {
                    from: *first,
                    skip: 0,
                    to: last,
                };
                if let Some(command) = self.search_command(text, range) {
                    out["rest"] = json!(command);
                }
                out["rest_turns"] = json!(range.text());
            }
            if self.story.dropped() > 0 {
                out["dropped"] = json!(self.story.dropped());
            }
            if self.fits(&out) || hits.pop().is_none() {
                return Ok(out);
            }
        }
    }

    fn search_command(&self, text: &str, range: Range) -> Option<String> {
        let words: Vec<_> = text.split_whitespace().collect();
        // As one argument, or a text that begins with a dash would be an option.
        // No stored text has a control character, so nothing was found if this has.
        let text = format!("--search={}", words.join(" "));
        self.command(&[&text, "--turns", &range.text()])
    }

    /// The turns with a command or a file name of which a part is not stored.
    fn partial(&self) -> BTreeSet<usize> {
        let turns = self.story.turns.iter().zip(&self.story.calls);
        let own = turns.filter(|(told, calls)| {
            told.did.as_ref().is_some_and(Did::partial)
                || calls.iter().any(|call| self.trail.partial(*call))
        });
        let loose = self.story.loose.iter();
        let loose = loose.filter(|(_, call)| self.trail.partial(*call));
        own.map(|(told, _)| told.n)
            .chain(loose.map(|(n, _)| *n))
            .collect()
    }

    /// A miss says nothing about what is not stored.
    fn unsearched(&self, inside: impl Fn(usize) -> bool) -> String {
        let turns = || self.story.turns.iter().filter(|t| inside(t.n));
        let cut = turns().filter(|t| t.turn.shortened).count();
        let places = 0..self.story.turns.len();
        let kept = places.filter(|i| inside(self.story.turns[*i].n));
        let kept = kept.filter_map(|i| self.story.digest(i));
        let lost = kept.filter(|did| did.incomplete || did.shortened).count();
        let mut text = "Checkpoints are not searched.".to_owned();
        if cut > 0 {
            text += &format!(" The stored text of {} is shortened.", policy::turns(cut));
        }
        if lost > 0 {
            let turns = policy::turns(lost);
            text += &format!(" Some commands or files of {turns} are not on record.");
        }
        let partial = self.partial().into_iter().filter(|n| inside(*n)).count();
        if partial > 0 {
            let turns = policy::turns(partial);
            text += &format!(" Commands or file names of {turns} are cut or left out.");
        }
        text
    }
}

/// The outline of a task divided into pages.
struct Plan {
    style: Style,
    first: Page,
    pages: Vec<Range>,
}

struct Page {
    out: Value,
    rest: Option<Range>,
}

/// One text of the history and where it stands.
struct Text<'a> {
    n: usize,
    at: i64,
    source: &'a str,
    place: &'static str,
    text: &'a str,
}

/// How a text is compared: without case, with plain quotes, and with one space
/// for any run of white space. Each letter comes with its place in the text.
fn letters(text: &str) -> Vec<(char, usize)> {
    let mut all: Vec<(char, usize)> = Vec::new();
    for (i, c) in text.chars().enumerate() {
        let c = match c {
            c if c.is_whitespace() => ' ',
            '\u{2018}'..='\u{201b}' | '\u{2032}' | '\u{2b9}' | '\u{2bc}' => '\'',
            '\u{201c}'..='\u{201f}' | '\u{2033}' | '\u{ab}' | '\u{bb}' => '"',
            c => c,
        };
        if c == ' ' && all.last().is_some_and(|(last, _)| *last == ' ') {
            continue;
        }
        // One letter can have a lower case of two, and a sigma looks different at
        // the end of a word.
        let small = c.to_lowercase().map(|c| if c == 'ς' { 'σ' } else { c });
        all.extend(small.map(|c| (c, i)));
    }
    all
}

fn lower(text: &str) -> Vec<char> {
    letters(text).into_iter().map(|(c, _)| c).collect()
}

/// The text around every hit. Hits that are close to each other share one.
fn snippets(text: &str, wanted: &[char]) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let letters = letters(text);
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
