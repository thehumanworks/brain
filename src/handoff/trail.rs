//! What the agent did: edited files and shell commands, never their output.
//! Tool hooks run on every call, often in parallel, so they append one line to
//! a small file beside the journal and open no database. The prompt hook creates
//! that file under the journal lock and writes a mark that names the note, so no
//! file means no capture. History only, nothing here permits an action.
use super::{
    events::skip,
    gate::{Excerpt, Kept},
    records::{Gone, Note, Session},
    sidecar::{self, append, draft, older, remove, remove_rest, same_file, swap, write},
};
use crate::{
    journal::valid_source,
    policy::{
        EDITED_FILES, MAX_FILES, TOOL_EVENT_LIMIT, TRAIL_HEAD_LIMIT, TRAIL_LIMIT, TRAIL_LINE_LIMIT,
        TURN_DIGEST_LIMIT, TURN_ID_LIMIT, tool_hooks,
    },
    project::Project,
    store::{Store, digest, now},
};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env, fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Step {
    Started,
    Ok,
    Failed,
    /// Finished, but the client does not say how.
    Ended,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Event {
    tool: String,
    at: i64,
    phase: Step,
    /// Shortened digests of the client's call and turn IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<Excerpt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<Excerpt>,
    /// Files of this checkout whose names are not here.
    #[serde(default, skip_serializing_if = "is_zero")]
    unnamed: usize,
    /// The checkout the files are relative to. Worktrees share a project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    outside: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shortened: bool,
    /// Only the name of the program is left.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    omitted: bool,
}

/// One distinct file and when it was last edited.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Edit {
    name: Excerpt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<String>,
    at: i64,
}

/// The files a note's sessions edited, the latest first. It outlives the entries
/// they come from, or a long run of commands would hide what was changed.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Edits {
    files: Vec<Edit>,
    /// Files whose names are gone. One that is edited again counts again.
    #[serde(default, skip_serializing_if = "is_zero")]
    more: usize,
}

impl Edits {
    fn add(&mut self, edit: Edit) {
        let same = |e: &&mut Edit| e.name == edit.name && e.checkout == edit.checkout;
        match self.files.iter_mut().find(same) {
            Some(known) => known.at = known.at.max(edit.at),
            None => self.files.push(edit),
        }
    }

    /// `marks` say what was edited before the entries in `calls`.
    fn of<'a>(note: &str, marks: impl Iterator<Item = &'a Line>, calls: &[Event]) -> Self {
        let mut all = Self::default();
        for event in calls.iter().rev().filter(|e| e.phase == Step::Ok) {
            for name in event.files.iter().rev() {
                all.add(Edit {
                    name: name.clone(),
                    checkout: event.checkout.clone(),
                    at: event.at,
                });
            }
        }
        // Each file starts with what all files before it knew.
        let known = marks.filter_map(|line| match line {
            Line::Mark(m) => m.edited.get(note),
            Line::Event(_) => None,
        });
        if let Some(known) = known.last() {
            known.files.iter().cloned().for_each(|e| all.add(e));
            all.more = known.more;
        }
        all.more += calls.iter().map(|e| e.unnamed).sum::<usize>();
        all.files.sort_by_key(|e| std::cmp::Reverse(e.at));
        all
    }

    fn drop_last(&mut self) {
        self.files.pop();
        self.more += 1;
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Later events of the turn belong to this note, or to none if it is empty.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Mark {
    note: String,
    at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<String>,
    /// Events lost before this file began, per note.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    dropped: BTreeMap<String, usize>,
    /// What those events edited, per note.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    edited: BTreeMap<String, Edits>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
enum Line {
    Event(Event),
    Mark(Mark),
}

fn short(digest: &str) -> String {
    digest.chars().take(12).collect()
}

fn native(id: &Value) -> Option<String> {
    let id = id.as_str()?;
    (!id.is_empty() && id.len() <= TURN_ID_LIMIT).then(|| short(&digest(id)))
}

fn checkout(p: &Project) -> Option<String> {
    Some(short(&digest(p.top.to_str()?)))
}

/// Both files, oldest line first.
fn both(path: &Path) -> (Vec<Line>, Vec<Line>) {
    sidecar::both(path, TRAIL_LIMIT)
}

fn full(file: &fs::File) -> bool {
    sidecar::full(file, TRAIL_LIMIT)
}

/// The mark that covers each event. The turn decides, because a hook can still
/// be writing when the next prompt arrives. A turn that has no mark, such as one
/// the client started itself, continues the work before it.
fn covering<'a>(all: &'a [Line], at: usize, event: &Event) -> Option<(usize, &'a Mark)> {
    let marks = |range: std::ops::Range<usize>| {
        let start = range.start;
        let marks = all[range].iter().enumerate();
        marks.filter_map(move |(i, line)| match line {
            Line::Mark(m) => Some((start + i, m)),
            Line::Event(_) => None,
        })
    };
    let same = |(_, m): &(usize, &Mark)| event.turn.is_some() && m.turn == event.turn;
    marks(0..at)
        .rfind(same)
        .or_else(|| marks(at..all.len()).find(same))
        .or_else(|| marks(0..at).next_back())
}

/// One entry per tool call of this note, the start and the end of a command joined.
fn calls(all: &[Line], note: &str) -> Vec<Event> {
    let mut found: Vec<Event> = Vec::new();
    for (i, line) in all.iter().enumerate() {
        let Line::Event(event) = line else { continue };
        let Some((mark, m)) = covering(all, i, event).filter(|(_, m)| m.note == note) else {
            continue;
        };
        let mut event = event.clone();
        // Keep a late event before the request that follows its own turn.
        let next = all[mark..].iter().find_map(|line| match line {
            Line::Mark(next) if next.turn != m.turn => Some(next.at.saturating_sub(1)),
            _ => None,
        });
        event.at = event.at.min(next.unwrap_or(i64::MAX)).max(m.at);
        // A command can outlive its turn, but a client may also reuse an ID.
        let earlier = found.iter_mut().rfind(|e| {
            let open = e.phase == Step::Started && event.phase != Step::Started;
            e.id.is_some() && e.id == event.id && (e.turn == event.turn || open)
        });
        match earlier {
            Some(first) => {
                let at = first.at.min(event.at);
                if first.phase == Step::Started {
                    *first = event;
                }
                first.at = at;
            }
            None => found.push(event),
        }
    }
    found
}

/// Start a new file and keep the full one as the older half. Drops the oldest
/// events, which the new file counts. Never waits. Only one process rotates.
fn rotate(path: &Path, file: &fs::File) -> Option<()> {
    flock(file, FlockOperation::NonBlockingLockExclusive).ok()?;
    if !same_file(file, path) {
        return None;
    }
    let (old, new) = both(path);
    let mut head = None;
    let mut dropped = BTreeMap::new();
    let kept: HashSet<_> = new
        .iter()
        .filter_map(|line| match line {
            Line::Event(e) => e.id.as_ref(),
            Line::Mark(m) => {
                m.dropped.iter().for_each(|(note, n)| {
                    let known = dropped.entry(note.clone()).or_insert(0);
                    *known = (*known).max(*n);
                });
                head = Some(m);
                None
            }
        })
        .collect();
    let mut notes = BTreeSet::new();
    for line in old.iter().chain(&new) {
        if let Line::Mark(m) = line {
            notes.extend(m.edited.keys().chain([&m.note]).filter(|n| !n.is_empty()));
        }
    }
    let mut edited = BTreeMap::new();
    for note in notes {
        let calls = calls(&old, note);
        let mut edits = Edits::of(note, old.iter().chain(&new), &calls);
        while edits.files.len() > EDITED_FILES {
            edits.drop_last();
        }
        if !edits.files.is_empty() || edits.more > 0 {
            edited.insert(note.clone(), edits);
        }
        let lost = calls
            .iter()
            .filter(|e| e.id.as_ref().is_none_or(|id| !kept.contains(id)))
            .count();
        if lost > 0 {
            *dropped.entry(note.clone()).or_insert(0) += lost;
        }
    }
    let mut head = Mark {
        dropped,
        edited,
        ..head?.clone()
    };
    while serde_json::to_string(&head).ok()?.len() > TRAIL_HEAD_LIMIT {
        let edits = head.edited.values_mut();
        let oldest = edits.filter(|e| !e.files.is_empty());
        oldest
            .min_by_key(|e| e.files.last().map(|f| f.at))?
            .drop_last();
    }
    swap(path, draft(path, &[Line::Mark(head)])?)
}

/// The session's tool calls belong to this note from here on. Call it under the
/// journal lock. Only a prompt hook may create the file.
pub(super) fn mark(
    store: &Store,
    p: &Project,
    source: &str,
    s: &Session,
    note: Option<&str>,
    time: i64,
    create: bool,
) {
    let path = store.trail(p, source);
    let turn = s.native_id.as_deref().map(short);
    let line = |note: &str, turn| {
        Line::Mark(Mark {
            note: note.into(),
            at: time,
            turn,
            dropped: BTreeMap::new(),
            edited: BTreeMap::new(),
        })
    };
    // The previous turn may have been on a task whose trail is already gone.
    // Its last events must not count towards this one.
    let earlier = s.recent.iter().rev();
    let mut earlier = earlier.filter_map(|r| Some(short(r.split_once(':')?.0)));
    let earlier = earlier.find(|t| Some(t) != turn.as_ref());
    let marks = [
        earlier.map(|t| line("", Some(t))),
        Some(line(note.unwrap_or_default(), turn)),
    ];
    let result = (|| {
        // A tool hook may rotate the file away between the open and the write.
        for _ in 0..3 {
            let file = append(&path, create)?;
            let known = file.metadata()?.len() > 0;
            for line in marks.iter().skip(known.into()).flatten() {
                write(&file, std::slice::from_ref(line))?;
            }
            if same_file(&file, &path) {
                if full(&file) {
                    rotate(&path, &file);
                }
                return Ok(());
            }
        }
        Err(io::Error::from(io::ErrorKind::ResourceBusy))
    })();
    // Without its mark, later work would count towards the previous task.
    if result.is_err_and(|e| e.kind() != io::ErrorKind::NotFound) {
        remove(&path);
    }
}

/// A tool hook. It never prints, fails or marks a gap, because the client may
/// block the tool or change its result.
pub fn record(store: &Store, harness: &str, reader: impl Read) {
    let mut bytes = Vec::new();
    let limit = TOOL_EVENT_LIMIT as u64;
    if reader.take(limit + 1).read_to_end(&mut bytes).is_ok()
        && bytes.len() <= TOOL_EVENT_LIMIT
        && let Ok(data) = serde_json::from_slice(&bytes)
    {
        let _ = try_record(store, harness, &data);
    }
}

fn try_record(store: &Store, harness: &str, data: &Value) -> Option<()> {
    let (name, tool) = (
        data["hook_event_name"].as_str()?,
        data["tool_name"].as_str()?,
    );
    let wanted = tool_hooks(harness)
        .iter()
        .any(|(event, tools)| *event == name && tools.split('|').any(|t| t == tool));
    if !wanted || skip(data, harness) || data["review_only"] == true {
        return None;
    }
    let source = format!("{harness}:{}", data["session_id"].as_str()?);
    let cwd = Path::new(data["cwd"].as_str()?);
    if !valid_source(&source) || !cwd.is_absolute() {
        return None;
    }
    let (path, file, p) = armed(store, harness, &source, cwd)?;
    let shell = tool.eq_ignore_ascii_case("bash");
    let (phase, exit) = outcome(harness, name, shell, data);
    let mut event = Event {
        tool: tool.into(),
        at: now(),
        phase,
        // Codex starts a patch in a shell command and ends it as a patch.
        id: native(&data["parent_tool_use_id"]).or_else(|| native(&data["tool_use_id"])),
        turn: native(&data["turn_id"]).or_else(|| native(&data["prompt_id"])),
        command: None,
        exit,
        files: Vec::new(),
        unnamed: 0,
        checkout: None,
        outside: false,
        shortened: false,
        omitted: false,
    };
    let input = &data["tool_input"];
    if shell {
        let (text, kept) =
            Excerpt::command(input["command"].as_str()?, data["transcript_path"].as_str())?;
        event.command = Some(text);
        event.shortened = kept == Kept::Shortened;
        event.omitted = kept == Kept::Program;
    } else {
        let paths = if tool == "apply_patch" {
            patched(input["command"].as_str()?)
        } else {
            let mut keys = ["file_path", "notebook_path", "path"].iter();
            vec![keys.find_map(|key| input[key].as_str())?]
        };
        event.checkout = checkout(&p);
        for path in paths {
            match inside(&p, cwd, path) {
                Place::Inside(name) if event.files.contains(&name) => (),
                Place::Inside(name) if event.files.len() < MAX_FILES => event.files.push(name),
                Place::Inside(_) | Place::Unnamed => event.unnamed += 1,
                Place::Outside => event.outside = true,
            }
        }
    }
    event.shortened |= event.unnamed > 0;
    let mut line = Line::Event(event);
    while serde_json::to_string(&line).ok()?.len() > TRAIL_LINE_LIMIT {
        let Line::Event(event) = &mut line else { break };
        event.files.pop()?;
        event.unnamed += 1;
        event.shortened = true;
    }
    write(&file, &[line]).ok()?;
    if full(&file) {
        rotate(&path, &file);
    }
    Some(())
}

/// The trail this session's prompt hook created, with the checkout the tool
/// worked in. Codex reports the command's own directory, so try the hook's too.
fn armed(
    store: &Store,
    harness: &str,
    source: &str,
    cwd: &Path,
) -> Option<(PathBuf, fs::File, Project)> {
    let start = (harness == "claude")
        .then(|| env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from))
        .flatten()
        .filter(|dir| dir.is_absolute());
    let here = Project::discover(cwd).ok();
    let known = [start.as_deref(), Some(cwd), Some(Path::new("."))];
    for p in known
        .into_iter()
        .flatten()
        .filter_map(|dir| Project::discover(dir).ok())
    {
        let path = store.trail(&p, source);
        if let Ok(file) = append(&path, false) {
            // Capture has paused in this project.
            if store.gap(&p) {
                return None;
            }
            let p = here.filter(|h| h.key() == p.key()).unwrap_or(p);
            return Some((path, file, p));
        }
    }
    None
}

/// Say no more than the client did. A successful Claude Code command has no exit
/// code, a finished Codex one has neither a result nor a code.
fn outcome(harness: &str, name: &str, shell: bool, data: &Value) -> (Step, Option<i64>) {
    let response = &data["tool_response"];
    match name {
        "PreToolUse" => (Step::Started, None),
        "PostToolUseFailure" => {
            let code = data["error"]
                .as_str()
                .and_then(|e| e.strip_prefix("Exit code "))
                .and_then(|e| e.split_whitespace().next()?.parse().ok());
            (Step::Failed, code.or_else(|| data["exit_code"].as_i64()))
        }
        // Sent to the background, where it may still be running.
        _ if response["backgroundTaskId"].is_string() => (Step::Started, None),
        _ if response["interrupted"] == true => (Step::Failed, None),
        _ if shell && harness == "codex" => (Step::Ended, None),
        _ => (Step::Ok, data["exit_code"].as_i64()),
    }
}

/// Header lines only. In the body every line starts with a space, `+`, `-` or `@`.
fn patched(patch: &str) -> Vec<&str> {
    let headers = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    patch
        .lines()
        .filter_map(|line| headers.iter().find_map(|h| line.strip_prefix(h)))
        .map(str::trim)
        .collect()
}

enum Place {
    Inside(Excerpt),
    Outside,
    /// Inside, with a name that is too long or looks like a credential.
    Unnamed,
}

fn inside(p: &Project, cwd: &Path, raw: &str) -> Place {
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    let path = match (raw.strip_prefix("~/"), env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => cwd.join(raw),
    };
    let mut full = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                full.pop();
            }
            part => full.push(part),
        }
    }
    // A link in the path can lead out of the checkout, or into it. The file and
    // its directory may be gone by now.
    let real = full.ancestors().skip(1).find_map(|dir| {
        let rest = full.strip_prefix(dir).ok()?;
        Some(dir.canonicalize().ok()?.join(rest))
    });
    let full = real.unwrap_or_else(|| full.clone());
    match full.strip_prefix(&p.top) {
        Ok(name) => name
            .to_str()
            .and_then(Excerpt::file)
            .map_or(Place::Unnamed, Place::Inside),
        Err(_) => Place::Outside,
    }
}

/// What a reader sees of one task, oldest first.
#[derive(Default)]
pub(super) struct Trail {
    calls: Vec<(String, Event)>,
    edits: Edits,
    /// The same edits with the session that made each.
    edited: Vec<(String, Edit)>,
    /// Sessions that lost entries, and up to which moment.
    gone: BTreeMap<String, i64>,
    pub dropped: usize,
}

/// What the agent did in one turn. It stays when the entries it sums up go.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Did {
    #[serde(skip_serializing_if = "is_zero")]
    pub commands: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub failures: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub edits: usize,
    /// Edited files, the latest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Excerpt>,
    #[serde(skip_serializing_if = "is_zero")]
    pub files_more: usize,
    /// The last commands that failed, in the order in which they ran.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<Ran>,
    /// The last of the others, in the same order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub last: Vec<Ran>,
    /// Entries were gone before this was written, so it counts too few.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    /// There were more commands or files than fit.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shortened: bool,
    /// A file outside the checkout was edited. Its name is not stored.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub outside: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Ran {
    pub command: Excerpt,
    phase: Step,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shortened: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    omitted: bool,
}

fn size(value: &impl Serialize) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |s| s.len() + 1)
}

impl Did {
    /// `calls` are those of one turn, oldest first. `edited` are the files whose
    /// entries may be gone already, the latest first.
    fn of(calls: &[&Event], edited: &[&Excerpt], incomplete: bool) -> Self {
        let shell = || calls.iter().rev().filter(|e| e.command.is_some());
        let failed = || shell().filter(|e| e.phase == Step::Failed);
        let edits = || {
            let all = calls.iter().rev().filter(|e| e.command.is_none());
            all.filter(|e| e.phase == Step::Ok)
        };
        let mut did = Self {
            commands: shell().count(),
            failures: failed().count(),
            edits: edits().count(),
            files_more: edits().map(|e| e.unnamed).sum(),
            incomplete,
            outside: edits().any(|e| e.outside),
            ..Self::default()
        };
        // Names get half of the room, so that a wide edit cannot hide a failure.
        let mut room = (TURN_DIGEST_LIMIT / 2).saturating_sub(size(&did));
        let mut seen = HashSet::new();
        let names = edits().flat_map(|e| e.files.iter().rev());
        for name in names.chain(edited.iter().copied()) {
            if !seen.insert(&**name) {
                continue;
            }
            if size(name) <= room {
                room -= size(name);
                did.files.push(name.clone());
            } else {
                did.files_more += 1;
                did.shortened = true;
            }
        }
        room += TURN_DIGEST_LIMIT / 2;
        for event in failed().chain(shell().filter(|e| e.phase != Step::Failed)) {
            let ran = Ran {
                command: event.command.clone().expect("a shell command"),
                phase: event.phase,
                exit: event.exit,
                shortened: event.shortened,
                omitted: event.omitted,
            };
            // The same command with the same end says nothing new.
            let same = if event.phase == Step::Failed {
                &mut did.failed
            } else {
                &mut did.last
            };
            if same.contains(&ran) {
                continue;
            }
            if size(&ran) > room {
                did.shortened = true;
                break;
            }
            room -= size(&ran);
            same.push(ran);
        }
        did.failed.reverse();
        did.last.reverse();
        // The names of the fields and the marks take room as well.
        while size(&did) > TURN_DIGEST_LIMIT {
            did.shortened = true;
            if !did.last.is_empty() {
                did.last.remove(0);
            } else if did.files.pop().is_some() {
                did.files_more += 1;
            } else {
                break;
            }
        }
        did
    }

    pub fn calls(&self) -> usize {
        self.commands + self.edits
    }

    /// Some text of a command or some name of a file is not here.
    pub fn partial(&self) -> bool {
        let mut ran = self.failed.iter().chain(&self.last);
        self.outside || self.files_more > 0 || ran.any(|r| r.shortened || r.omitted)
    }
}

impl Trail {
    /// The trail of a note, from every session that was on it.
    pub fn of(store: &Store, p: &Project, n: &Note) -> Self {
        let Some(id) = &n.trail else {
            return Self::default();
        };
        Self::load(store, p, &n.sources(), id)
    }

    pub fn load(store: &Store, p: &Project, sources: &BTreeSet<String>, note: &str) -> Self {
        let mut trail = Self::default();
        for source in sources {
            let (mut all, new) = both(&store.trail(p, source));
            all.extend(new);
            // An older half counts what it knew, and the newer one all of it.
            let dropped = all.iter().filter_map(|line| match line {
                Line::Mark(m) => m.dropped.get(note),
                Line::Event(_) => None,
            });
            let dropped = *dropped.max().unwrap_or(&0);
            trail.dropped += dropped;
            // The oldest file begins with the mark that held when it did.
            if let Some(Line::Mark(first)) = all.first().filter(|_| dropped > 0) {
                trail.gone.insert(source.clone(), first.at);
            }
            let calls = calls(&all, note);
            let edits = Edits::of(note, all.iter(), &calls);
            for edit in edits.files {
                trail.edited.push((source.clone(), edit.clone()));
                trail.edits.add(edit);
            }
            trail.edits.more += edits.more;
            trail
                .calls
                .extend(calls.into_iter().map(|e| (source.clone(), e)));
        }
        trail.calls.sort_by_key(|(_, e)| e.at);
        let edits = &mut trail.edits.files;
        edits.sort_by_key(|e| std::cmp::Reverse(e.at));
        trail.edited.sort_by_key(|(_, e)| std::cmp::Reverse(e.at));
        trail
    }

    pub fn len(&self) -> usize {
        self.calls.len()
    }

    /// The session and the time of one entry.
    pub fn when(&self, call: usize) -> (&str, i64) {
        let (source, event) = &self.calls[call];
        (source, event.at)
    }

    /// The session and the time of every edited file.
    pub fn edited(&self) -> impl Iterator<Item = (&str, i64)> {
        self.edited.iter().map(|(source, e)| (&**source, e.at))
    }

    /// Sum up the entries and the edited files of one turn, given by their place.
    /// `since` is when it began.
    pub fn digest(&self, calls: &[usize], edited: &[usize], source: &str, since: i64) -> Did {
        let calls: Vec<_> = calls.iter().map(|i| &self.calls[*i].1).collect();
        let edited: Vec<_> = edited.iter().map(|i| &self.edited[*i].1.name).collect();
        let incomplete = self.gone.get(source).is_some_and(|gone| *gone >= since);
        Did::of(&calls, &edited, incomplete)
    }

    /// The text a search looks at, for one entry.
    pub fn text(&self, call: usize) -> impl Iterator<Item = (&'static str, &Excerpt)> {
        let event = &self.calls[call].1;
        let command = event.command.iter().map(|c| ("command", c));
        command.chain(event.files.iter().map(|f| ("file", f)))
    }

    /// That text is not all there was.
    pub fn partial(&self, call: usize) -> bool {
        let event = &self.calls[call].1;
        event.shortened || event.omitted || event.outside
    }

    pub fn is_empty(&self) -> bool {
        self.calls.is_empty() && self.dropped == 0 && self.edits.files.is_empty()
    }

    /// Distinct files, last edited first, and how many more there were.
    pub fn files(&self) -> (Vec<&str>, usize) {
        let mut files: Vec<&str> = Vec::new();
        for edit in &self.edits.files {
            if !files.contains(&&*edit.name) {
                files.push(&edit.name);
            }
        }
        let more = files.len().saturating_sub(MAX_FILES) + self.edits.more;
        files.truncate(MAX_FILES);
        (files, more)
    }

    /// All files edited in this checkout, not in another worktree. Of those
    /// whose names are gone only the number is known.
    pub fn files_in(&self, p: &Project) -> (Vec<String>, usize) {
        let here = checkout(p);
        let files = self.edits.files.iter().filter(|e| e.checkout == here);
        (files.map(|e| e.name.to_string()).collect(), self.edits.more)
    }

    /// The session behind the latest entry since then.
    pub fn last_source(&self, since: i64) -> Option<&String> {
        let last = self.calls.last().filter(|(_, e)| e.at >= since);
        last.map(|(source, _)| source)
    }

    /// The last shell command since then. "started" means nothing reported its end.
    pub fn last_command(&self, since: i64) -> Option<Value> {
        let (_, event) = self
            .calls
            .iter()
            .rfind(|(_, e)| e.command.is_some() && e.at >= since)?;
        Some(event.shown())
    }

    /// One entry as a reader sees it.
    pub fn entry(&self, call: usize) -> (i64, Value) {
        let (source, event) = &self.calls[call];
        let mut entry = json!({"type":"tool","at":event.at,"source":source,"tool":event.tool});
        let shown = event.shown();
        entry
            .as_object_mut()
            .unwrap()
            .extend(shown.as_object().unwrap().clone());
        (event.at, entry)
    }
}

impl Event {
    fn shown(&self) -> Value {
        let mut out = json!({});
        if let Some(command) = &self.command {
            out["command"] = json!(command);
        }
        if !self.files.is_empty() {
            out["files"] = json!(self.files);
        }
        if self.outside {
            out["outside"] = json!(true);
        }
        out["phase"] = json!(self.phase);
        if self.command.is_some() && self.phase != Step::Started {
            out["exit"] = self.exit.map_or(json!("unknown"), |code| json!(code));
        }
        if self.shortened {
            out["shortened"] = json!(true);
        }
        if self.omitted {
            out["omitted"] = json!(true);
        }
        out
    }
}

/// Delete one note's events, or give them to the note that took it over. Call it
/// under the journal lock.
pub(super) fn forget(store: &Store, gone: &Gone) {
    for source in &gone.sources {
        let path = store.trail_of(&gone.project, source);
        if let Some(to) = &gone.into {
            rename(&path, &gone.note, to);
            continue;
        }
        remove_rest(&path, &[older(&path)]);
        let (old, new) = both(&path);
        let all: Vec<_> = old.iter().chain(&new).cloned().collect();
        let ours = |line: &Line| {
            matches!(line, Line::Mark(m) if m.note == gone.note
                || m.dropped.contains_key(&gone.note)
                || m.edited.contains_key(&gone.note))
        };
        if !all.iter().any(ours) {
            continue;
        }
        let keep = all.iter().enumerate().filter_map(|(i, line)| match line {
            Line::Event(e) => covering(&all, i, e)
                .is_some_and(|(_, m)| m.note != gone.note)
                .then(|| line.clone()),
            // Keep an empty mark, or what follows would join the task before it.
            Line::Mark(m) => {
                let mut m = m.clone();
                m.dropped.remove(&gone.note);
                m.edited.remove(&gone.note);
                if m.note == gone.note {
                    m.note.clear();
                }
                Some(Line::Mark(m))
            }
        });
        let kept: Vec<_> = keep.collect();
        let named = |line: &Line| matches!(line, Line::Mark(m) if !m.note.is_empty());
        if kept.iter().any(named) {
            replace(&path, &kept);
        } else {
            remove(&path);
        }
    }
}

fn replace(path: &Path, lines: &[Line]) {
    if draft(path, lines).is_some_and(|d| d.persist(path).is_ok()) {
        remove_rest(path, &[]);
    } else {
        // Better no history than one that outlives its note.
        remove(path);
    }
}

/// What this session did for one note now belongs to another.
fn rename(path: &Path, from: &str, to: &str) {
    let (old, new) = both(path);
    let mut all: Vec<_> = old.into_iter().chain(new).collect();
    let mut found = false;
    for line in &mut all {
        let Line::Mark(m) = line else { continue };
        if m.note == from {
            m.note = to.into();
            found = true;
        }
        if let Some(n) = m.dropped.remove(from) {
            *m.dropped.entry(to.into()).or_insert(0) += n;
            found = true;
        }
        if let Some(edits) = m.edited.remove(from) {
            let all = m.edited.entry(to.into()).or_default();
            edits.files.into_iter().for_each(|e| all.add(e));
            all.files.sort_by_key(|e| std::cmp::Reverse(e.at));
            all.more += edits.more;
            found = true;
        }
    }
    if found {
        replace(path, &all);
    }
}

/// Every trail of a project. The notes stay.
pub(super) fn forget_all(store: &Store, project: &str) -> io::Result<()> {
    sidecar::remove_all(&store.trail_prefix(project))
}
