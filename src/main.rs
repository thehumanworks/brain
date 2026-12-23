use anyhow::{Context, Result, bail, ensure};
use brain::{
    args::Args,
    handoff::{self, Past, Range},
    install::{self, Action},
    journal::{self, Save},
    policy,
    project::Project,
    store::{Store, now},
};
use serde_json::{Value, json};
use std::{env, ffi::OsString, io, path::Path, process::ExitCode};

fn main() -> ExitCode {
    let argv: Vec<_> = env::args_os().skip(1).collect();
    if trail(&argv) {
        return ExitCode::SUCCESS;
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("brain: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn source() -> Option<String> {
    let mut ids = [
        ("claude", "CLAUDE_CODE_SESSION_ID"),
        ("codex", "CODEX_THREAD_ID"),
        ("pi", "PI_SESSION_ID"),
    ]
    .into_iter()
    .filter_map(|(h, k)| env::var(k).ok().map(|id| format!("{h}:{id}")))
    .filter(|s| journal::valid_source(s));
    let only = ids.next()?;
    ids.next().is_none().then_some(only)
}

/// The tool hook, as the installer writes it. Its client can block a tool or
/// show an error for anything but silence, so not even bad arguments may fail.
fn trail(argv: &[OsString]) -> bool {
    let mut args = argv.iter();
    let mut db = None;
    let verb = loop {
        match args.next().map(|arg| (arg, arg.to_str())) {
            Some((_, Some("--db"))) => db = args.next().map(|db| db.to_str()),
            Some((_, Some(arg))) if arg.starts_with("--db=") => db = Some(arg.get(5..)),
            Some((verb, _)) => break verb,
            None => return false,
        }
    };
    if verb != "_trail" {
        return false;
    }
    // A path that cannot be read as text must not lead to the default journal.
    if let [harness] = args.as_slice()
        && let Some(harness) = harness.to_str()
        && db != Some(None)
        && let Ok(store) = Store::resolve(db.flatten())
    {
        handoff::record(&store, harness, io::stdin().lock());
    }
    true
}

fn run() -> Result<()> {
    let argv = env::args_os()
        .map(|s| {
            s.into_string()
                .map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))
        })
        .collect::<Result<Vec<_>>>()?;
    let Some(args) = Args::parse(&argv)? else {
        return Ok(());
    };
    let db = args.text("db");
    if args.command() == "_hook" {
        if let Ok(store) = Store::resolve(db)
            && let Some(line) = handoff::hook(&store, args.required("harness")?, io::stdin().lock())
        {
            println!("{line}");
        }
        return Ok(());
    }
    let store = Store::resolve(db)?;
    if matches!(args.command(), "install" | "uninstall") {
        return setup(&args, store);
    }
    let p = Project::discover(Path::new(args.text("path").unwrap_or(".")))?;
    match args.command() {
        "brain" | "resume" => resume(&args, &store, &p),
        "checkpoint" => {
            let edit = Save {
                task: args.required("task")?.into(),
                progress: args.required("progress")?.into(),
                goal: args.text("goal").map(String::from),
                expect: args.integer("expect")?.unwrap_or(0),
                next_step: args.text("next").map(String::from),
                evidence: args.text("evidence").map(String::from),
                status: args.text("status").unwrap_or("active").into(),
                source: args.text("source").map(String::from).or_else(source),
                files: args.files(),
            };
            let saved = handoff::checkpoint(&store, &p, edit, args.text("turn"))?;
            let warning =
                (saved.status == "active" && saved.files.is_empty()).then_some(policy::NO_FILES);
            if args.has("json") {
                let mut out = serde_json::to_value(&saved)?;
                if let Some(text) = warning {
                    out["warning"] = json!(text);
                }
                println!("{out}");
            } else {
                println!("{} r{} · {}", saved.task, saved.revision, saved.status);
                if let Some(edited) = &saved.files_from_trail {
                    let edited = files_seen(&serde_json::to_value(edited)?);
                    println!("Edited and not named with --file: {edited}");
                }
                if let Some(text) = warning {
                    println!("{text}");
                }
            }
            if saved.status == "done" {
                eprintln!(
                    "This task is now closed and 'brain resume' will not list it. Save any remaining work under a new ID."
                );
            }
            Ok(())
        }
        _ => bail!("unknown command, see brain --help"),
    }
}

fn setup(args: &Args, mut store: Store) -> Result<()> {
    let action = match (args.command(), args.has("check")) {
        ("uninstall", _) => Action::Uninstall,
        (_, true) => Action::Check,
        _ => Action::Install,
    };
    let here = args.has("here");
    let quiet = args.has("quiet");
    let transcripts = args.has("transcripts");
    ensure!(here || !transcripts, "--transcripts needs --here");
    let harnesses: Vec<_> = ["claude", "codex", "pi"]
        .into_iter()
        .filter(|s| args.has(s))
        .collect();
    if !here || !harnesses.is_empty() {
        let base = install::run(action, &harnesses, store.explicit.as_deref(), quiet, here)?;
        if let Some(db) = base
            && store.explicit.as_ref() != Some(&db)
        {
            store = Store::resolve(Some(db.to_str().context("invalid database path")?))?;
        }
    }
    if here {
        let project = Project::discover(Path::new("."))?;
        match action {
            Action::Check => {
                store.check(&project)?;
                ensure!(
                    !transcripts || store.transcripts(&project),
                    "transcript pointers are off in this project"
                );
            }
            Action::Install => {
                store.enroll(&project, true)?;
                if transcripts {
                    store.allow_transcripts(&project, true)?;
                }
            }
            Action::Uninstall if transcripts => {
                store.allow_transcripts(&project, false)?;
                if !quiet {
                    println!(
                        "Transcript pointers disabled. Recorded paths and tool calls erased for {}",
                        project.root.display()
                    );
                }
                return Ok(());
            }
            Action::Uninstall => store.enroll(&project, false)?,
        }
        if !quiet {
            let label = if action == Action::Uninstall {
                "disabled"
            } else {
                "enabled"
            };
            println!("Automatic capture {label} for {}", project.root.display());
            if action != Action::Uninstall {
                let state = if store.transcripts(&project) {
                    "enabled. Agents here can find past session files, which hold tool output"
                } else {
                    "disabled"
                };
                println!("Transcript pointers {state}");
            }
        }
    }
    Ok(())
}

fn resume(args: &Args, store: &Store, p: &Project) -> Result<()> {
    let task = args.text("task");
    let open = args.text("open");
    let revision = args.integer("revision")?;
    let current = args.has("current");
    let md = args.has("markdown");
    let json = args.has("json");
    let timeline = args.has("timeline");
    ensure!(!md || !json, "choose either --json or --markdown");
    ensure!(
        revision.is_none() || task.is_some(),
        "--revision needs a task"
    );
    ensure!(
        usize::from(task.is_some()) + usize::from(open.is_some()) + usize::from(current) <= 1,
        "choose a task, --current or --open"
    );
    let turns = args.text("turns").map(Range::parse).transpose()?;
    let search = args.text("search");
    let past = match (timeline, turns, search) {
        (false, None, None) => None,
        (true, None, None) => Some(Past::Timeline),
        (false, Some(range), None) => Some(Past::Turns(range)),
        (false, None, Some(text)) => Some(Past::Search(text)),
        _ => bail!("choose one of --timeline, --turns and --search"),
    };
    ensure!(
        past.is_none() || (task.is_some() && revision.is_none()),
        "--timeline, --turns and --search need a task and no --revision"
    );
    let transcript = args.has("transcript");
    ensure!(
        !transcript || (task.is_some() && revision.is_none() && past.is_none() && !md),
        "--transcript needs a task and no --revision, --markdown or read of the history"
    );
    if store.paused(p) {
        eprintln!(
            "Automatic capture is paused here because a hook missed an event. Check the last session, then run 'brain install --here'."
        );
    }
    let entry = if let Some(reference) = open {
        handoff::open(store, p, reference, source().as_deref())
            .map_err(|err| {
                if matches!(err.downcast_ref::<rusqlite::Error>().and_then(|e|e.sqlite_error_code()),
                        Some(rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::CannotOpen)) {
                    err.context("consuming a one-use reference needs write access to the journal. Ask for one-time approval of this exact lookup or inspect with 'brain resume'")
                } else {err}
            })?
    } else if current {
        let id = source().context("cannot identify one active harness session")?;
        handoff::current(store, p, &id)?
    } else if let Some(id) = task {
        Some(if transcript {
            handoff::transcripts(store, p, id)?
        } else if let Some(past) = &past {
            handoff::past(store, p, id, past)?
        } else {
            handoff::read(store, p, id, revision)?
        })
    } else {
        ensure!(!md, "choose a task to export");
        let rows = handoff::list(store, p)?;
        if json {
            println!("{}", serde_json::to_string(&rows)?);
        } else if rows.is_empty() {
            println!("No open handovers in this project.");
        } else {
            for row in rows {
                summary(&row);
            }
        }
        let done = handoff::completed(store, p)?;
        if !done.is_empty() {
            eprintln!(
                "Recently completed and not listed: {}. Read one with 'brain resume ID'.",
                done.join(", ")
            );
        }
        return Ok(());
    };
    if json {
        println!("{}", serde_json::to_string(&entry)?);
    } else if let Some(value) = entry {
        show(&value, md);
    } else {
        println!("No current handover. Run brain resume to inspect open tasks.");
    }
    Ok(())
}

fn label(v: &Value) -> String {
    let id = v["task"].as_str().unwrap_or("handover");
    let rev = v["revision"]
        .as_i64()
        .map(|n| format!(" r{n}"))
        .unwrap_or_default();
    format!("{id}{rev}")
}

fn summary(v: &Value) {
    let status = v["status"]
        .as_str()
        .map(|s| format!(" · {s}"))
        .unwrap_or_default();
    // A request can have several lines, and a list one for each task.
    let line = |key: &str| {
        let words = v[key].as_str()?.split_whitespace();
        Some(words.collect::<Vec<_>>().join(" "))
    };
    let goal = line("goal").unwrap_or_default();
    println!("{}{status} · {goal}", label(v));
    let age = v["updated_at"].as_i64().map(|at| policy::age(now() - at));
    let turn = v["last_turn"].as_str().filter(|t| v["status"] != *t);
    let facts = [
        v["age"].as_str().map(String::from).or(age),
        v["client"].as_str().map(String::from),
        turn.map(|t| format!("last turn {t}")),
    ];
    let facts: Vec<_> = facts.into_iter().flatten().collect();
    println!("    {}", facts.join(" · "));
    for (key, name) in [("first_request", "first"), ("latest_request", "latest")] {
        if let Some(text) = line(key).filter(|t| *t != goal) {
            println!("    {name}: {text}");
        }
    }
}

// Indented Markdown blocks keep prior agent text literal, including code fences.
fn show(v: &Value, md: bool) {
    if let Some(choices) = v["options"].as_array() {
        println!("Choose a task and run the command below it.");
        for c in choices {
            summary(c);
            println!("    {}", c["open"].as_str().unwrap_or_default());
        }
        if let (Some(more), Some(list)) = (v["more"].as_u64(), v["list"].as_str()) {
            println!("{more} more: {list}");
        }
        return;
    }
    if let Some(files) = v["transcripts"].as_array() {
        return pointers(v, files);
    }
    let title = label(v);
    let kind = v["kind"].as_str().unwrap_or("handover");
    let about = v["about"]
        .as_str()
        .unwrap_or("Verify the current request and checkout before acting.");
    if md {
        println!("# Handover · {title}\n\n{kind} · {about}\n");
    } else {
        println!("{title} · {kind}");
    }
    for (key, field) in [
        ("reason", "Review"),
        ("latest_request", "Latest request"),
        ("previous_request", "Previous request"),
        ("first_request", "First request"),
        ("first_request_shortened", "First one shortened"),
        ("turns", "Captured turns"),
        ("dropped", "Dropped turns"),
        ("files_edited", "Files edited"),
        ("files_edited_more", "More files edited"),
        ("last_command", "Last command"),
        ("dropped_tools", "Dropped tool calls"),
        ("trail_omitted", "Tool calls left out"),
        ("status", "Status"),
        ("goal", "Goal"),
        ("progress", "Saved progress"),
        ("reported_reply", "Reported reply"),
        ("excerpts_only", "Shortened text"),
        ("evidence", "Reported evidence"),
        ("next_step", "Next check"),
        ("unverified_next", "Unverified plan"),
        ("unblock_condition", "Unblock when"),
        ("source", "Source"),
        ("latest_source", "Last session"),
        ("head", "Recorded HEAD"),
        ("files", "Tracked files"),
        ("changed_files", "Changed files"),
        ("files_from_trail", "Edited, not named"),
        ("head_changed", "HEAD changed"),
    ] {
        let val = match &v[key] {
            Value::String(s) => s.clone(),
            Value::Array(a) if !a.is_empty() => a
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) if n.as_i64() != Some(0) => n.to_string(),
            edited @ Value::Object(_) if key == "files_from_trail" => files_seen(edited),
            call @ Value::Object(_) => format!(
                "{} ({})",
                call["command"].as_str().unwrap_or_default(),
                outcome(call)
            ),
            _ => continue,
        };
        let val = if key == "reason" {
            explain(&val).to_owned()
        } else {
            val.replace(char::is_control, " ")
        };
        if md {
            println!("## {field}\n\n    {val}\n");
        } else {
            println!("  {field:<19} {val}");
        }
    }
    for (key, field) in [
        ("history", "Full history"),
        ("turn", "Turn"),
        ("transcript", "Client transcripts"),
    ] {
        if !md && let Some(text) = v[key].as_str() {
            println!("  {field:<19} {text}");
        }
    }
    let hits = v["hits"].as_array();
    if let Some(entries) = v["timeline"].as_array().or(hits) {
        let name = match hits {
            Some(_) => "Found",
            None if v["outline"] == true => "Outline",
            None => "Timeline",
        };
        println!(
            "{}",
            if md {
                format!("## {name}\n")
            } else {
                format!("\n{name}\n")
            }
        );
        for entry in entries {
            moment(entry, md);
        }
        if entries.is_empty() {
            let what = if hits.is_some() {
                "This text is not"
            } else {
                "No turns or checkpoints"
            };
            println!("{what} on record.");
        }
    }
    if let Some(more) = v["more"].as_u64().filter(|n| *n > 0) {
        println!("{more} more hits");
    }
    if let Some(rest) = v["rest"].as_str() {
        println!("The rest: {rest}");
    }
}

/// The edited files that a checkpoint did not name, with what became of them.
fn files_seen(v: &Value) -> String {
    let changed = v["changed"].as_array();
    let names = v["files"].as_array().into_iter().flatten();
    let mut all: Vec<_> = names
        .filter_map(|name| {
            let differs = changed.is_some_and(|c| c.contains(name));
            Some(format!(
                "{}{}",
                name.as_str()?,
                if differs { " (changed since)" } else { "" }
            ))
        })
        .collect();
    if let Some(more) = v["more"].as_u64().filter(|n| *n > 0) {
        all.push(format!("{more} more"));
    }
    all.join(", ")
}

/// Where the clients keep their own files, with what a stat says about each now.
fn pointers(v: &Value, files: &[Value]) {
    println!("{} · transcripts", label(v));
    println!("  {}", v["about"].as_str().unwrap_or_default());
    for f in files {
        let size = |key: &str| match f[key].as_u64() {
            Some(n) => format!("{n} bytes"),
            None => "no file".into(),
        };
        let now = match f["exists"].as_bool() {
            Some(true) => size("size"),
            Some(false) => "missing".into(),
            None => "cannot tell".into(),
        };
        let at = utc(f["recorded_at"].as_i64().unwrap_or(0));
        println!("\n{}", f["source"].as_str().unwrap_or_default());
        println!("  Path      {}", f["path"].as_str().unwrap_or_default());
        println!("  Recorded  {} at {at}", size("recorded_size"));
        println!("  Now       {now}");
    }
    if files.is_empty() {
        println!("\nNo client named a session file for this task.");
    }
}

/// How a tool call went, as far as the client said.
fn outcome(call: &Value) -> String {
    let phase = call["phase"].as_str().unwrap_or("unknown");
    let mut text = match &call["exit"] {
        Value::Null => phase.into(),
        Value::Number(code) => format!("{phase}, exit {code}"),
        _ => format!("{phase}, exit unknown"),
    };
    if call["omitted"] == true {
        text += ", arguments omitted";
    }
    text
}

/// What was done in a turn, in short.
fn digest(did: &Value) -> Vec<String> {
    let number = |key: &str| did[key].as_u64().filter(|n| *n > 0);
    let mut all = Vec::new();
    if let Some(n) = number("commands") {
        let failed = number("failed").map(|n| format!(", {n} failed"));
        all.push(format!("{n} commands{}", failed.unwrap_or_default()));
    }
    let names = did["files"].as_array().into_iter().flatten();
    let mut files: Vec<_> = names.filter_map(Value::as_str).map(String::from).collect();
    files.extend(number("files_more").map(|n| format!("{n} more")));
    if !files.is_empty() {
        all.push(format!("edited {}", files.join(", ")));
    }
    if let Some(n) = number("checkpoints") {
        all.push(format!("{n} checkpoints"));
    }
    if let Some(n) = number("unanswered") {
        all.push(format!("{n} calls without an answer yet"));
    }
    if !did["incomplete"].is_null() {
        all.push("some calls are gone".into());
    }
    all
}

/// Entries that stand for several others, and hits of a search.
fn other(v: &Value) -> Option<(Vec<String>, Vec<String>)> {
    let time = |key: &str| utc(v[key].as_i64().unwrap_or(0));
    let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
    let count = v["count"].as_u64().unwrap_or(0);
    let source = v["source"].as_str().map(String::from);
    if v["in"].is_string() {
        let mut title = vec![time("at"), format!("Turn {}", v["turn"]), text("in")];
        title.extend(source);
        return Some((title, vec![text("text")]));
    }
    Some(match v["type"].as_str()? {
        "range" => {
            let turns = format!("Turns {}", text("turns"));
            (
                vec![format!("{} to {}", time("from"), time("to")), turns],
                digest(v),
            )
        }
        "dropped" => {
            let turns = format!("Turns {}", text("turns"));
            (vec![turns, format!("{count} dropped")], vec![])
        }
        "checkpoints" => {
            let title = format!("Checkpoints r{}", text("revisions"));
            (vec![time("at"), title, format!("{count} in all")], vec![])
        }
        "tools" => {
            let mut title = vec![format!("After turn {}, no answer yet", v["after"])];
            title.extend(source);
            (title, vec![])
        }
        _ => return None,
    })
}

/// One entry of a timeline, an outline or a search.
fn moment(v: &Value, md: bool) {
    let text = |key: &str| v[key].as_str().map(|s| s.replace(char::is_control, " "));
    // What an outline adds to an entry: what was done, and how to read it all.
    let close = || {
        let indent = if md { "    " } else { "  " };
        let did = if v["did"].is_object() { &v["did"] } else { v };
        let mut lines = Vec::new();
        if v["type"] == "turn" || v["did"].is_object() {
            lines.extend(
                digest(did)
                    .into_iter()
                    .map(|line| format!("did       {line}")),
            );
        }
        for ran in did["ran"].as_array().into_iter().flatten() {
            let command = ran["command"].as_str().unwrap_or_default();
            lines.push(format!("ran       {command} ({})", outcome(ran)));
        }
        if did["shortened"] == true && v["did"].is_object() {
            lines.push("ran       more than is listed here".into());
        }
        lines.extend(text("read").map(|command| format!("read      {command}")));
        for line in lines {
            println!("{indent}{}", line.replace(char::is_control, " "));
        }
        println!();
    };
    if let Some((title, lines)) = other(v) {
        let title = title.join(" · ");
        println!("{}", if md { format!("### {title}\n") } else { title });
        for line in lines {
            let line = line.replace(char::is_control, " ");
            println!("{}{line}", if md { "    " } else { "  " });
        }
        return close();
    }
    if v["type"] == "tool" {
        let mut what: Vec<_> = text("command").into_iter().collect();
        let files = v["files"].as_array().into_iter().flatten();
        what.extend(files.filter_map(Value::as_str).map(String::from));
        if v["outside"] == true {
            what.push("a file outside the checkout".into());
        }
        if what.is_empty() {
            what.push("a file whose name was left out".into());
        }
        let what = what.join(", ").replace(char::is_control, " ");
        let time = utc(v["at"].as_i64().unwrap_or(0));
        let mut title = vec![time, text("tool").unwrap_or_default(), outcome(v)];
        title.extend(text("source"));
        if v["shortened"] == true {
            title.push("shortened".into());
        }
        let title = title.join(" · ");
        if md {
            println!("### {title}\n\n    {what}\n");
        } else {
            println!("{title}\n  {what}\n");
        }
        return;
    }
    let kind = match (v["revision"].as_i64(), v.get("request")) {
        (Some(n), _) => format!("Checkpoint r{n}"),
        (None, Some(_)) => "Request".into(),
        (None, None) => "Continued without a new request".into(),
    };
    let mut title = vec![utc(v["at"].as_i64().unwrap_or(0)), kind];
    title.extend(v["turn"].as_u64().map(|n| format!("turn {n}")));
    title.extend(["status", "end", "source"].into_iter().filter_map(text));
    if v["shortened"] == true {
        title.push("shortened".into());
    }
    let title = title.join(" · ");
    println!("{}", if md { format!("### {title}\n") } else { title });
    for key in ["request", "reply", "progress", "evidence"] {
        if let Some(value) = text(key) {
            println!("{}{key:<9} {value}", if md { "    " } else { "  " });
        }
    }
    close();
}

/// Days to a calendar date, after Howard Hinnant's civil_from_days.
fn utc(ms: i64) -> String {
    let (days, secs) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000) / 1000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (secs / 3600, secs / 60 % 60, secs % 60);
    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn explain(reason: &str) -> &str {
    match reason {
        "blocked" => "The task is blocked.",
        "completed" => "This task is already complete.",
        "files_changed" => "Named files changed or are unreadable. Inspect the diff.",
        "head_changed" => "The recorded Git commit differs from this checkout.",
        "head_unknown" => "Git HEAD could not be verified.",
        "no_files_tracked" => "The writer did not name files to check.",
        "unverified_checkpoint" => "This revision has no current turn information.",
        "newer_request" => "A later request supersedes the recorded next step.",
        "newer_unanswered_request" => "The newer request has no confirmed answer.",
        "interrupted" => "The previous agent was interrupted.",
        "unanswered_request" => "The latest request has no confirmed answer.",
        "unconfirmed_turn" => "The answer could not be matched to a user turn.",
        "incomplete_capture" => "Some context is missing or was deliberately omitted.",
        "concurrent_work" => "Two sessions diverged. Review both handovers.",
        "missed_event" => {
            "A hook failed to record work. Check the source session, then run brain install --here."
        }
        "open_full_record" => "Read the full handover by task ID.",
        _ => reason,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn times_read_as_calendar_dates() {
        for (secs, text) in [
            (0, "1970-01-01 00:00:00 UTC"),
            (951_782_400, "2000-02-29 00:00:00 UTC"),
            (1_735_689_599, "2024-12-31 23:59:59 UTC"),
            (4_107_542_400, "2100-03-01 00:00:00 UTC"),
        ] {
            assert_eq!(super::utc(secs * 1000), text);
        }
    }
}
