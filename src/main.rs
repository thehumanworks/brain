use anyhow::{Context, Result, bail, ensure};
use brain::{
    args::Args,
    handoff::{self, Past, Range},
    install::{self, Action},
    journal::{self, Save},
    policy,
    project::Project,
    render::{self, Form},
    store::Store,
};
use serde_json::json;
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
    handoff::catch_up(&store);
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
                    let edited = render::files_seen(&serde_json::to_value(edited)?);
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
    let form = match (json, md) {
        (true, _) => Form::Json,
        (_, true) => Form::Markdown,
        _ => Form::Text,
    };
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
        (true, range, None) => Some(Past::Timeline(range)),
        (false, Some(range), None) => Some(Past::Turns(range)),
        (false, range, Some(text)) => Some(Past::Search(text, range)),
        (true, _, Some(_)) => bail!("choose --timeline or --search"),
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
            handoff::past(store, p, id, past, form)?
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
                let mut line = String::new();
                render::summary(&mut line, &row);
                print!("{line}");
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
    if let Some(value) = entry {
        print!("{}", form.print(&value));
    } else if json {
        println!("null");
    } else {
        println!("No current handover. Run brain resume to inspect open tasks.");
    }
    Ok(())
}
