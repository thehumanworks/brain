//! No archive, model or dialogue read. Only a fixed lookup hint and a fixed
//! reminder can enter privileged context. Keep prompt text and task data out of it.
use super::{
    gate::{Excerpt, HookOutput},
    records::{self, Note, Offer, Phase, Session, Turn},
    trail,
    transcript::Pointer,
    view::{command, select, stamp},
};
use crate::{
    journal::{valid_source, valid_task},
    policy::{
        CODEX_HEADER_LIMIT, CONTINUE_PHRASES, DEPENDENT_REPLIES, EVENT_LIMIT, HINT, HOOK_WAIT,
        HUMAN_ORIGINS, LOCK_BUDGET, MIN_LOCK_WAIT, RECENT_PROMPTS, REMINDER, SYNTHETIC_PREFIXES,
        TASK_PHRASES, TURN_ID_LIMIT,
    },
    project::Project,
    store::{self, Store, digest, nonce, now},
};
use anyhow::Result;
use rusqlite::{Transaction, TransactionBehavior};
use serde_json::Value;
use std::{
    env, fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::Instant,
};

pub fn hook(store: &Store, harness: &str, reader: impl Read) -> Option<HookOutput> {
    let mut buf = Vec::new();
    reader
        .take(EVENT_LIMIT as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > EVENT_LIMIT {
        // An over-budget input cannot safely supply its own cwd. Use only the
        // actual process directory when it belongs to an enrolled project.
        if let Ok(p) = Project::discover(Path::new(".")) {
            missed(store, &p);
        }
        return None;
    }
    let data: Value = serde_json::from_slice(&buf).ok()?;
    let name = data["hook_event_name"].as_str()?;
    let neutral = (name == "Stop").then(HookOutput::neutral).flatten();
    if skip(&data, harness) {
        return neutral;
    }
    let source = format!("{harness}:{}", data["session_id"].as_str()?);
    if !valid_source(&source) {
        return neutral;
    }
    let cwd = Path::new(data["cwd"].as_str()?);
    if !cwd.is_absolute() {
        return neutral;
    }
    let start = (harness == "claude")
        .then(|| env::var_os("CLAUDE_PROJECT_DIR"))
        .flatten();
    let p = session_project(store, cwd, start.as_deref().map(Path::new))?;
    match capture(store, &p, &source, name, &data) {
        Ok(hint) => hint.or(neutral),
        Err(_) => {
            if matches!(
                name,
                "UserPromptSubmit" | "Stop" | "StopFailure" | "Interrupt"
            ) {
                missed(store, &p);
            }
            neutral
        }
    }
}

/// Claude Code reports the directory after any `cd`, such as into a submodule.
/// A correction typed there still belongs to the project the session started in.
pub(super) fn session_project(store: &Store, cwd: &Path, start: Option<&Path>) -> Option<Project> {
    let here = Project::discover(cwd).ok();
    let start = start
        .filter(|dir| dir.is_absolute())
        .and_then(|dir| Project::discover(dir).ok());
    match (start, here) {
        // Keep the directory within one project. It can be a linked worktree.
        (Some(start), here)
            if here.as_ref().is_none_or(|p| p.key() != start.key())
                && store.enrolled(&start).unwrap_or(true) =>
        {
            Some(start)
        }
        (_, here) => here,
    }
}

/// Unenrolled projects have nothing to miss. A marker there would only
/// discredit their manual checkpoints. If the journal cannot say, mark it.
pub(super) fn missed(store: &Store, p: &Project) {
    if store.enrolled(p).unwrap_or_else(|_| store.path.is_file()) {
        store.mark_gap(p);
    }
}

pub(super) fn skip(data: &Value, harness: &str) -> bool {
    if !matches!(harness, "claude" | "codex" | "pi")
        || !data["agent_id"].is_null()
        || !data["agentId"].is_null()
        || !data["sessionId"].is_null()
        || (data["stop_hook_active"] == true && data["hook_event_name"] != "Stop")
        || env::var_os("BRAIN_NO_CAPTURE").is_some()
    {
        return true;
    }
    if harness == "claude"
        && (env::var_os("PI_CODING_AGENT").is_some()
            || env::var("CLAUDE_CODE_ENTRYPOINT").is_ok_and(|s| s.starts_with("sdk")))
    {
        return true;
    }
    if let Some(origin) = data["origin"].as_str()
        && !HUMAN_ORIGINS.contains(&origin)
    {
        return true;
    }
    if harness == "pi" && data["origin"] != "interactive" {
        return true;
    }
    if let Some(prompt) = data["prompt"].as_str() {
        let prompt = prompt.trim_start();
        if SYNTHETIC_PREFIXES.iter().any(|s| prompt.starts_with(s)) {
            return true;
        }
    }
    false
}

fn capture(
    store: &Store,
    p: &Project,
    source: &str,
    name: &str,
    data: &Value,
) -> Result<Option<HookOutput>> {
    let started = Instant::now();
    let Some(mut db) = store.existing_within(true, HOOK_WAIT)? else {
        return Ok(None);
    };
    if !store::enabled(&db, p)? || store.gap(p) {
        return Ok(None);
    }
    if source.starts_with("codex:") && codex_batch(data) {
        return Ok(None);
    }
    let head = if matches!(name, "UserPromptSubmit" | "Stop") {
        p.head()
    } else {
        None
    };
    let transcript = store
        .transcripts(p)
        .then(|| Pointer::observe(source, &data["transcript_path"], now()))
        .flatten();
    // Giving up here pauses capture, so use what is left of the time budget.
    let left = LOCK_BUDGET.saturating_sub(started.elapsed());
    db.busy_timeout(left.max(MIN_LOCK_WAIT))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !store::enabled(&tx, p)? || store.gap(p) {
        return Ok(None);
    }
    let time = now();
    // First, or a prompt on an expired note would renew it before anyone sees
    // that the tool calls of its previous life have to go.
    let gone = records::cleanup(&tx, time)?;
    let previous = Session::get(&tx, p, source, time)?;
    let known = previous.is_some();
    let mut s = previous.unwrap_or_default();
    let id = data["turn_id"]
        .as_str()
        .or_else(|| data["prompt_id"].as_str())
        .filter(|id| !id.is_empty() && id.len() <= TURN_ID_LIMIT)
        .map(digest);
    let mut result = None;
    match name {
        "SessionStart" => match data["source"].as_str() {
            Some("startup") if !known => s.armed = true,
            Some("startup") => return Ok(None),
            Some("clear" | "fork") => s = Session::default(),
            origin => {
                s.armed = false;
                s.offer = None;
                // The summary may have dropped the reminder.
                s.reminded &= origin != Some("compact");
            }
        },
        "UserPromptSubmit" => {
            let prompt = data["prompt"].as_str().unwrap_or("").trim();
            let mut conflicting = false;
            if let Some(key) = &id {
                // Retry of the same event is harmless. Reuse of a turn ID
                // for different text cannot safely keep the previous action.
                let fingerprint = format!("{key}:{}", digest(prompt));
                if s.recent.contains(&fingerprint) {
                    return Ok(None);
                }
                conflicting = s.recent.iter().any(|old| old.starts_with(key));
                if s.recent.len() >= RECENT_PROMPTS {
                    s.recent.remove(0);
                }
                s.recent.push(fingerprint);
            }
            let was_armed = std::mem::take(&mut s.armed);
            s.ambiguous = conflicting || (s.awaiting && (s.native_id.is_none() || id.is_none()));
            s.native_id = id;
            s.awaiting = true;
            s.turn = None;
            s.offer = None;
            let omitted = data["truncated"] == true
                || data["attachments"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty());
            let attach = conflicting || omitted;
            match request(prompt) {
                Some(Some(task))
                    if !attach && s.link.as_ref().is_some_and(|l| l.handle == task) =>
                {
                    // Keep the existing link, otherwise an exact repeat
                    // detaches the next correction from the named checkpoint.
                    s.turn = Some(nonce()?);
                }
                Some(exact) if !attach && (was_armed || exact.is_some()) => {
                    let found = select(&tx, p, source, exact, time)?;
                    if found.is_empty() {
                        // A mistyped ID selects nothing. Stay on the current
                        // task so that the next correction still reaches it.
                        s.awaiting = false;
                    } else {
                        s.link = None;
                        let reference = format!("h.{}", nonce()?);
                        if let Some(hint) = hint(store, &reference)? {
                            s.offer = Some(Offer {
                                digest: digest(&reference),
                                explicit: exact.map(str::to_owned),
                                selection: stamp(&found)?,
                                created: time,
                            });
                            result = Some(hint);
                        }
                    }
                }
                Some(None) if !attach => {
                    // Bare continuation in an established conversation does
                    // not replace a substantive request or resurrect an offer.
                    if s.link.is_some() {
                        s.turn = Some(nonce()?);
                    } else {
                        s.awaiting = false;
                    }
                }
                _ => {
                    let (text, limited) = Excerpt::request(prompt);
                    let turn = Turn {
                        at: time,
                        source: source.into(),
                        request: Some(text.clone()),
                        reply: None,
                        end: Phase::Pending,
                        shortened: limited || omitted || prompt.is_empty(),
                    };
                    let note = Note {
                        source: Some(source.into()),
                        requested_by: Some(source.into()),
                        phase: Phase::Pending,
                        request: Some(text),
                        limited: limited || attach || prompt.is_empty(),
                        head,
                        generation: Some(nonce()?),
                        log: vec![turn],
                        ..Note::default()
                    };
                    submit(&tx, p, &mut s, note, time)?;
                }
            }
            // Pi drops the hint from a long prompt or one with attachments.
            // A lookup matters more. If both do not fit, remind on a later prompt.
            if !attach && !s.reminded {
                let both = match &result {
                    Some(lookup) => format!("{REMINDER}\n{lookup}"),
                    None => REMINDER.into(),
                };
                if HookOutput::context(&both)?.is_some() {
                    s.reminded = true;
                    result = Some(both);
                }
            }
        }
        "Stop" | "Interrupt" | "StopFailure" => {
            // Another tool's Stop hook can send the agent back to work. The
            // reply to that same prompt replaces the one already recorded.
            let continued = name == "Stop"
                && data["stop_hook_active"] == true
                && id.is_some()
                && id == s.native_id;
            if !s.awaiting && !continued {
                return Ok(None);
            }
            if id.is_some() && s.native_id.is_some() && id != s.native_id {
                return Ok(None);
            }
            let repeat = !s.awaiting;
            s.awaiting = false;
            s.offer = None;
            if let Some(link) = &s.link
                && let Some(mut n) = Note::read(&tx, p, &link.handle, time)?
                && n.version == link.version
            {
                let handle = link.handle.clone();
                let answer = data["last_assistant_message"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                // Never attribute the previous agent's reply to an interrupted receiver.
                n.answer = None;
                let mut shortened = false;
                if s.ambiguous || s.native_id.is_some() != id.is_some() {
                    n.phase = Phase::Uncertain;
                } else if name != "Stop" || answer.is_none() {
                    n.phase = Phase::Interrupted;
                } else if let Some(answer) = answer {
                    let (text, limited) = Excerpt::reply(answer);
                    n.phase = Phase::Answered;
                    n.answer = Some(text);
                    shortened = limited || data["truncated"] == true;
                    n.partial |= shortened;
                    n.head = head;
                }
                if n.phase != Phase::Answered {
                    // An eventual reply must not revive the interrupted step.
                    n.covered_revision = None;
                }
                n.finish(time, source, repeat, shortened);
                n.source = Some(source.into());
                n.sessions.insert(source.into());
                n.save(&tx, p, &handle, time)?;
                s.bind(&handle, &n);
            }
        }
        _ => return Ok(None),
    }
    let output = result
        .as_deref()
        .map(HookOutput::context)
        .transpose()?
        .flatten();
    // Ask again under the lock, after which turning it off erases every path.
    // A session that is done with its task has nothing to put a path on.
    let working = s.link.is_some() || s.offer.is_some();
    s.transcript = transcript.filter(|_| working && store.transcripts(p));
    s.point(&tx, p, time)?;
    trail::tidy(store, &gone, time);
    if name == "UserPromptSubmit" {
        let note = match &s.link {
            Some(link) => Note::read(&tx, p, &link.handle, time)?.and_then(|n| n.trail),
            None => None,
        };
        trail::mark(store, p, source, &s, note.as_deref(), time, true);
    }
    s.put(&tx, p, source, time)?;
    tx.commit()?;
    Ok(output)
}

fn submit(
    tx: &Transaction,
    p: &Project,
    s: &mut Session,
    mut fresh: Note,
    time: i64,
) -> Result<()> {
    let mut handle = format!("@{}", &nonce()?[..16]);
    if let Some(link) = &s.link
        && let Some(mut previous) = Note::read(tx, p, &link.handle, time)?
    {
        if link.version == previous.version {
            handle.clone_from(&link.handle);
            fresh.conflict = previous.conflict;
            previous.log.append(&mut fresh.log);
            fresh.log = previous.log;
            fresh.dropped = previous.dropped;
            fresh.transcripts = previous.transcripts;
            fresh.sessions = previous.sessions;
            fresh.trail = previous.trail.take();
            fresh.traced = previous.traced.take();
            let depends_on_prior = fresh.request.as_deref().is_some_and(|r| {
                let reply = r.trim_end_matches(['.', '!']).to_ascii_lowercase();
                DEPENDENT_REPLIES.contains(&reply.as_str())
            });
            if matches!(
                previous.phase,
                Phase::Pending | Phase::Interrupted | Phase::Uncertain
            ) || depends_on_prior
            {
                // Keep a separate, clearly labeled prior request. "Yes" is
                // not enough evidence to infer an action.
                fresh.limited = true;
                fresh.previous_request = previous.request.or(previous.previous_request);
            }
        } else {
            // A concurrent session changed the task. Keep both drafts and
            // withhold the shared action until someone reconciles them.
            previous.conflict = true;
            previous.save(tx, p, &link.handle, time)?;
            fresh.conflict = true;
        }
    }
    fresh.sessions.extend(fresh.source.clone());
    fresh.partial = fresh.limited;
    fresh.save(tx, p, &handle, time)?;
    s.bind(&handle, &fresh);
    s.turn = Some(nonce()?);
    Ok(())
}

fn request(prompt: &str) -> Option<Option<&str>> {
    let mut words = prompt
        .trim_end_matches(['!', '?'])
        .split_whitespace()
        .collect::<Vec<_>>();
    if words
        .first()
        .is_some_and(|s| s.eq_ignore_ascii_case("please"))
    {
        words.remove(0);
    }
    if let [verb, noun, id] = words.as_slice()
        && TASK_PHRASES
            .iter()
            .any(|[v, n]| verb.eq_ignore_ascii_case(v) && noun.eq_ignore_ascii_case(n))
    {
        let id = id.trim_matches(char::from(96));
        if valid_task(id) || id.strip_prefix('@').is_some_and(valid_task) {
            return Some(Some(id));
        }
    }
    let phrase = words.join(" ").trim_end_matches('.').to_ascii_lowercase();
    CONTINUE_PHRASES.contains(&phrase.as_str()).then_some(None)
}

fn hint(store: &Store, reference: &str) -> Result<Option<String>> {
    let Some(command) = command(store, &["resume", "--open", reference, "--json"]) else {
        return Ok(None);
    };
    let prompt = format!("{HINT}\n{command}");
    Ok(HookOutput::context(&prompt)?.map(|_| prompt))
}

// Codex 0.179 emits the same hook events for the TUI and `codex exec`.
// When available, inspect only the native metadata header, never dialogue.
// Do not follow arbitrary paths supplied on stdin.
fn codex_batch(data: &Value) -> bool {
    if data["source"] == "exec" || data["originator"] == "codex_exec" {
        return true;
    }
    let Some(file) = data["transcript_path"].as_str() else {
        return false;
    };
    let Some(root) = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|p| p.join(".codex")))
    else {
        return true;
    };
    matches!(
        batch_header(Path::new(file), &root, &data["session_id"]),
        Ok(true)
    )
}

pub(super) fn batch_header(file: &Path, root: &Path, id: &Value) -> Result<bool> {
    use rustix::fs::{Mode, OFlags, open};
    let sessions = root.join("sessions").canonicalize()?;
    if !file.is_absolute()
        || !file.starts_with(&sessions)
        || file.canonicalize()? != file
        || file.extension().is_none_or(|s| s != "jsonl")
    {
        return Ok(false);
    }
    let fd = open(
        file,
        OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let input = fs::File::from(fd);
    if !input.metadata()?.is_file() {
        return Ok(false);
    }
    let mut line = Vec::new();
    BufReader::new(input.take(CODEX_HEADER_LIMIT)).read_until(b'\n', &mut line)?;
    let header: Value = serde_json::from_slice(&line)?;
    let m = &header["payload"];
    Ok(header["type"] == "session_meta"
        && (&m["id"] == id || &m["session_id"] == id)
        && (m["source"] == "exec"
            || m["originator"] == "codex_exec"
            || m["source"].get("subagent").is_some()))
}
