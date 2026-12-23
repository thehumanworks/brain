//! Six scenarios per ordered pair of clients, run against the actual executable.
mod support;
use brain::policy;
use serde_json::{Value, json};
use std::{fs, io::Write, process::Stdio};
use support::{AGENTS, BRAIN, Lab, var};

fn transfer(from: &str, to: &str) {
    let t = Lab::new();
    t.install();
    t.start(from, "out");
    let reminder = t.context(from, "out", "one", "Check the fallback");
    assert!(reminder.contains("use the brain-checkpoint skill."));
    assert!(!reminder.contains("fallback") && !reminder.contains("--open"));
    t.checkpoint(from, "out");
    assert_eq!(
        t.event(from, "out", "Stop", "one", "Ready for verification")
            .trim(),
        "{}"
    );

    // 1. The new process must open the actual lookup the hook provided.
    let args = t.offer(to, "normal", &t.repo, "Continue where I left off.");
    assert!(t.open(to, "another-session", &t.repo, &args).is_null());
    let cp = t.open(to, "normal", &t.repo, &args);
    assert_eq!(cp["kind"], "checkpoint", "{from} -> {to}: {cp}");
    assert_eq!(cp["next_step"], "Proceed with rollout");
    assert!(t.open(to, "normal", &t.repo, &args).is_null());

    // 2. The receiving worktree has uncommitted differences at the same HEAD.
    let linked = t.dir.path().join("linked");
    t.git(&[
        "worktree",
        "add",
        "--detach",
        linked.to_str().unwrap(),
        "HEAD",
    ]);
    fs::write(linked.join("retry.txt"), "fallback=2").unwrap();
    let drift = t.receive(to, "worktree", &linked, "Resume task retries");
    assert_eq!(drift["reason"], "files_changed");
    assert!(drift["next_step"].is_null());

    // 3. A completely separate enrolled project with the same basename sees nothing.
    let other = t.dir.path().join("second/prototype");
    fs::create_dir_all(other.join(".git")).unwrap();
    assert!(
        t.command()
            .current_dir(&other)
            .args(["install", "--here"])
            .output()
            .unwrap()
            .status
            .success()
    );
    t.hook(
        to,
        "foreign",
        "SessionStart",
        &other,
        json!({"source":"startup"}),
    );
    let foreign = json!({"prompt":"Resume task retries"});
    let hint = t.hook(to, "foreign", "UserPromptSubmit", &other, foreign);
    assert!(hint.contains("brain-checkpoint") && !hint.contains("--open"));

    // 4. The previous process dies after a correction. No Stop, no transcript.
    let correction = "Stop rollout. Reproduce the timeout first.";
    assert!(t.prompt(from, "out", "two", correction).is_empty());
    let review = t.receive(to, "crash", &t.repo, "continue");
    assert_eq!(review["latest_request"], correction);
    assert_eq!(review["reason"], "newer_unanswered_request");
    assert!(review["next_step"].is_null());
    assert!(!review.to_string().contains("Proceed"));

    // 5. A docs detour does not displace an exact task request.
    t.start(from, "detour");
    t.prompt(from, "detour", "docs", "Document a new flag");
    t.event(from, "detour", "Stop", "docs", "Updated README");
    let exact = t.receive(to, "named", &t.repo, "Continue task retries");
    assert_eq!(exact["task"], "retries");
    assert_eq!(exact["latest_request"], correction);

    // 6. An ambiguous continuation gets a choice, even when one task is stale.
    let choose = t.receive(to, "ask", &t.repo, "continue");
    assert_eq!(choose["kind"], "choose");
    assert_eq!(choose["count"], 2);
    assert!(!choose.to_string().contains("Proceed"));
    assert_eq!(t.json(&["resume", "--json"]).as_array().unwrap().len(), 2);

    // 7. The user answers, and that task goes on in this session.
    t.event(to, "ask", "Stop", "read", "Which one?");
    t.prompt(to, "ask", "answer", "The rollout, please");
    let options = choose["options"].as_array().unwrap();
    let entry = options.iter().find(|o| o["task"] == "retries").unwrap();
    assert_eq!(entry["latest_request"], correction);
    let args = shell_words::split(entry["open"].as_str().unwrap()).unwrap();
    assert!(t.open(to, "another-session", &t.repo, &args).is_null());
    let chosen = t.open(to, "ask", &t.repo, &args);
    assert_eq!(chosen["task"], "retries");
    assert_eq!(chosen["reason"], "newer_unanswered_request");
    assert!(t.open(to, "ask", &t.repo, &args).is_null());
    t.event(to, "ask", "Stop", "answer", "Reproduced it");
    let after = t.json(&["resume", "retries", "--json"]);
    assert_eq!(after["latest_request"], "The rollout, please");
    assert_eq!(after["previous_request"], correction);
    assert_eq!(after["reported_reply"], "Reproduced it");
    assert_eq!(t.json(&["resume", "--json"]).as_array().unwrap().len(), 2);
    let text = t.run(&["resume"]);
    assert!(text.contains("retries r1 · active · Verify"), "{text}");
    assert!(text.contains(&format!("    just now · {to} · last turn answered\n")));
    assert!(text.contains("    latest: The rollout, please\n"));
    assert!(!t.db.exists(), "an index was created");
}

// policy: pick.binds, project.no-merge, select.open, select.ambiguous, turn.pending, note.per-session
// policy: lookup.null, lookup.size, hook.fixed-text, open.same-session
// policy: verify.receiver, record.no-index
#[test]
fn all_six_directions() {
    for from in AGENTS {
        for to in AGENTS {
            if from != to {
                transfer(from, to);
            }
        }
    }
}

#[test]
fn help_describes_only_the_continuity_surface() {
    let t = Lab::new();
    let help = t.run(&["--help"]);
    for cmd in ["resume", "checkpoint", "install", "uninstall"] {
        assert!(help.contains(cmd));
    }
    for old in [
        "_hook",
        "watch",
        "self-update",
        "search",
        "index ",
        "service ",
    ] {
        assert!(!help.contains(old));
    }
    assert_eq!(t.run(&["help", "resume"]), t.run(&["resume", "--help"]));
    let help = t.run(&["checkpoint", "--help"]);
    for (field, limit) in [
        ("goal", policy::GOAL_LIMIT),
        ("progress", policy::PROGRESS_LIMIT),
        ("next", policy::NEXT_LIMIT),
        ("evidence", policy::EVIDENCE_LIMIT),
    ] {
        assert!(help.contains(&format!("--{field} {limit}")), "{help}");
    }
    let spec = t.run(&["--usage-spec"]).parse::<usage::Spec>().unwrap();
    assert_eq!(spec.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(t.json(&["resume", "--json"]), json!([]));
    assert!(!t.db.exists());
    assert!(!t.db.with_extension("tasks").exists());
}

// policy: save.replaces, save.tokenless
#[test]
fn markdown_preserves_evidence_and_never_exports_turn_tokens() {
    let t = Lab::new();
    t.install();
    t.start("pi", "writer");
    t.prompt("pi", "writer", "u", "Inspect the retry timer");
    t.checkpoint("pi", "writer");
    let updated = t.json(&[
        "checkpoint",
        "retries",
        "--expect",
        "1",
        "--progress",
        "Test verified",
        "--next",
        "Confirm rollback",
        "--evidence",
        "One test passed",
        "--json",
    ]);
    assert_eq!(updated["revision"], 2);
    let stale = t.run(&["resume", "retries", "--markdown"]);
    assert!(stale.contains("One test passed"));
    assert!(
        !stale.contains("Confirm rollback"),
        "tokenless update with captured prompt must require review"
    );
    assert!(!stale.contains("Turn"));
    assert!(
        t.run(&["resume", "retries", "--revision", "1", "--markdown"])
            .contains("historical")
    );
    for args in [
        &["resume", "retries", "--markdown", "--json"][..],
        &["resume", "--markdown"],
        &["resume", "retries", "--revision", "0"],
        &["resume", "--open", "bogus", "--current"],
        &[
            "checkpoint",
            "retries",
            "--expect",
            "1",
            "--progress",
            "stale",
            "--next",
            "skip",
        ],
    ] {
        let output = t.command().args(args).output().unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty() && !output.stderr.is_empty(),
            "{args:?} {output:?}"
        );
    }
}

// policy: record.projects
#[test]
fn default_manual_workflow_without_install_and_private_disable() {
    let t = Lab::new();
    t.run(&[
        "checkpoint",
        "test",
        "--goal",
        "Demonstrate a save",
        "--progress",
        "Review ready",
        "--next",
        "Inspect the test",
        "--file",
        "retry.txt",
    ]);
    assert!(t.run(&[]).contains("test r1"));
    assert_eq!(
        t.json(&["resume", "test", "--json"])["next_step"],
        "Inspect the test"
    );
    t.run(&["install", "--here"]);
    assert_eq!(
        t.json(&["resume", "test", "--json"])["next_step"],
        "Inspect the test"
    );
    t.install();
    t.start("codex", "source");
    t.prompt("codex", "source", "one", "Review the new patch");
    assert_eq!(t.json(&["resume", "--json"]).as_array().unwrap().len(), 2);
    t.run(&["uninstall", "--here"]);
    assert_eq!(t.json(&["resume", "--json"]).as_array().unwrap().len(), 1);
    assert!(t.prompt("codex", "source", "two", "Other work").is_empty());
    // Brain was killed before it had deleted everything. Any command will do it.
    let tasks = t.db.with_extension("tasks");
    let db = rusqlite::Connection::open(&tasks).unwrap();
    let project: String = db
        .query_row("SELECT project FROM projects", [], |r| r.get(0))
        .unwrap();
    let project = brain::store::digest(&project);
    let left = format!("{}.trail-{project}-left", tasks.display());
    fs::write(&left, "PLANTED").unwrap();
    db.execute(
        "INSERT INTO session_links(project,source,updated,data)
            SELECT project,'erase:all',9223372036854775807,'{}' FROM projects",
        [],
    )
    .unwrap();
    t.run(&["resume"]);
    assert!(!fs::exists(&left).unwrap());
    let kept = t.json(&["resume", "test", "--revision", "1", "--json"]);
    assert_eq!(kept["goal"], "Demonstrate a save");
    t.run(&["uninstall", "--claude", "--codex", "--pi"]);
}

// policy: skip.nested, skip.synthetic
#[test]
fn inactive_synthetic_and_subagent_events_stay_out() {
    let t = Lab::new();
    t.run(&["install", "--claude", "--codex", "--pi"]);
    t.start("claude", "human");
    t.prompt("claude", "human", "one", "An unenrolled prompt");
    assert!(!t.db.with_extension("tasks").exists());
    t.run(&["install", "--here"]);
    for details in [
        json!({"agent_id":"child","prompt":"a subagent"}),
        json!({"prompt":"<task-notification>background agent"}),
        json!({"origin":"sdk","prompt":"automatic"}),
        json!({"prompt":"generated","stop_hook_active":true}),
    ] {
        assert!(
            t.hook("claude", "test", "UserPromptSubmit", &t.repo, details)
                .is_empty()
        );
    }
    assert!(
        t.hook(
            "codex",
            "test",
            "UserPromptSubmit",
            &t.repo,
            json!({"source":"exec","prompt":"batch"})
        )
        .is_empty()
    );
    assert_eq!(t.json(&["resume", "--json"]), json!([]));
}

// policy: done.named
#[test]
fn a_completed_task_is_named_when_the_list_leaves_it_out() {
    let t = Lab::new();
    let run = |args: &[&str]| {
        let output = t.command().args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let review = [
        "checkpoint",
        "review",
        "--goal",
        "Review the config",
        "--progress",
        "macOS builds, Linux is unverified",
    ];
    let open = [&review[..], &["--next", "Build on Linux"]].concat();
    assert_eq!(run(&open).1, "");
    assert_eq!(run(&["resume"]).1, "");
    let close = ["--status", "done", "--evidence", "Built", "--expect", "1"];
    let (saved, notice) = run(&[&review[..], &close].concat());
    assert_eq!(saved, "review r2 · done\n");
    assert!(notice.contains("closed") && notice.contains("new ID"));
    // JSON output keeps its shape. The notice goes to stderr.
    for (args, list) in [
        (&["resume"][..], "No open handovers in this project.\n"),
        (&["resume", "--json"], "[]\n"),
    ] {
        let (stdout, stderr) = run(args);
        assert_eq!(stdout, list);
        assert!(stderr.contains("not listed: review."), "{stderr}");
    }
    assert!(run(&["resume", "review"]).0.contains("Linux is unverified"));
}

// policy: events.claude, events.codex, wait.client
#[test]
fn each_client_matches_a_callback_to_its_own_turn_id() {
    let t = Lab::new();
    t.install();
    for agent in AGENTS {
        let now = || -> Value {
            let mut c = t.command();
            c.env(var(agent), "s")
                .args(["resume", "--current", "--json"]);
            serde_json::from_slice(&c.output().unwrap().stdout).unwrap()
        };
        t.prompt(agent, "s", "one", "First request");
        t.prompt(agent, "s", "two", "Second request");
        t.event(agent, "s", "Stop", "one", "Old reply");
        assert_eq!(now()["status"], "pending", "{agent}");
        t.event(agent, "s", "Stop", "two", "");
        assert_eq!(now()["status"], "interrupted", "{agent}");
        t.prompt(agent, "s", "three", "Third request");
        t.event(agent, "s", "Stop", "three", "Actual reply");
        assert_eq!(now()["reported_reply"], "Actual reply", "{agent}");
    }
    for (agent, file) in [
        ("claude", ".claude/settings.json"),
        ("codex", ".codex/hooks.json"),
    ] {
        let config = fs::read(t.dir.path().join(file)).unwrap();
        let config: Value = serde_json::from_slice(&config).unwrap();
        for event in policy::hook_events(agent) {
            let hook = &config["hooks"][event][0]["hooks"][0];
            assert_eq!(
                hook["timeout"],
                policy::HOOK_TIMEOUT_SECS,
                "{agent} {event}"
            );
        }
    }
}

// policy: skip.sdk, skip.no-capture, gap.event-limit, gap.marker
#[test]
fn unattended_events_are_skipped_and_an_oversized_one_pauses_capture() {
    let t = Lab::new();
    t.install();
    let send = |env: &[(&str, &str)], body: &str| {
        let mut child = t.command();
        let mut child = child
            .args(["_hook", "claude"])
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(body.as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
        t.json(&["resume", "--json"]).as_array().unwrap().len()
    };
    let body = json!({"hook_event_name":"UserPromptSubmit","session_id":"s","cwd":t.repo,
        "prompt":"Fix it"});
    let body = body.to_string();
    assert_eq!(send(&[("BRAIN_NO_CAPTURE", "1")], &body), 0);
    assert_eq!(send(&[("CLAUDE_CODE_ENTRYPOINT", "sdk-py")], &body), 0);
    // Whitespace after the JSON changes nothing but the size.
    let pad = |size: usize| format!("{body}{}", " ".repeat(size - body.len()));
    assert_eq!(send(&[], &pad(policy::EVENT_LIMIT)), 1);
    let warned = || {
        let output = t.command().arg("resume").output().unwrap();
        String::from_utf8(output.stderr).unwrap().contains("paused")
    };
    assert!(!warned());
    send(&[], &pad(policy::EVENT_LIMIT + 1));
    assert!(warned());
    let marker = fs::read_dir(t.db.parent().unwrap())
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().contains(".gap-"));
    assert_eq!(marker.unwrap().metadata().unwrap().len(), 0);
    t.run(&["install", "--here"]);
    assert!(!warned());
}

// policy: source.identity
#[test]
fn a_source_comes_from_one_native_session_or_the_flag() {
    let t = Lab::new();
    let save = |task: &str, env: &[(&str, &str)], extra: &[&str]| {
        let mut c = t.cmd_at(&t.repo, BRAIN);
        c.arg("--db").arg(&t.db).envs(env.iter().copied());
        c.args(["checkpoint", task, "--goal", "g", "--progress", "p"]);
        let output = c.args(["--next", "n", "--json"]).args(extra).output();
        let saved: Value = serde_json::from_slice(&output.unwrap().stdout).unwrap();
        saved["source"].clone()
    };
    let (codex, pi) = (("CODEX_THREAD_ID", "a"), ("PI_SESSION_ID", "b"));
    assert_eq!(save("one", &[codex], &[]), "codex:a");
    assert_eq!(save("two", &[codex, pi], &[]), Value::Null);
    let flag = ["--source", "claude:c"];
    assert_eq!(save("three", &[codex], &flag), "claude:c");
}

const GOAL: &str = "The retry timer in src/retry.py fires twice after a restart. Find out why \
    and fix it. Do not touch the scheduler module, another team owns it.";
const DIAGNOSIS: &str = "Found it: restore_state() re-arms the timer and so does start().";

// policy: timeline.read, timeline.append, lookup.history
#[test]
fn a_receiver_gets_the_goal_and_can_read_the_whole_story() {
    // The turns after the first, with None for a process killed before it answers.
    let killed = [
        (
            "ok, fix the backoff regression too",
            Some("It still fails 1 in 5 runs."),
        ),
        ("try it", None),
    ];
    let clean = [("Now rename the flag.", Some("Renamed it to rearm_pending."))];
    let long = DIAGNOSIS.repeat(14);
    for (reply, later) in [
        (DIAGNOSIS, &killed[..]),
        (DIAGNOSIS, &clean[..]),
        (&long, &[][..]),
    ] {
        let t = Lab::new();
        t.install();
        t.start("claude", "c");
        t.prompt("claude", "c", "p0", GOAL);
        t.event("claude", "c", "Stop", "p0", reply);
        for (i, (prompt, reply)) in later.iter().enumerate() {
            let turn = format!("p{}", i + 1);
            t.prompt("claude", "c", &turn, prompt);
            if let Some(reply) = reply {
                t.event("claude", "c", "Stop", &turn, reply);
            }
        }
        let seen = t.receive("codex", "x", &t.repo, "continue");
        let (goal, latest) = match later.last() {
            Some((prompt, _)) => ("first_request", *prompt),
            None => ("latest_request", GOAL),
        };
        assert_eq!(seen[goal], GOAL, "{seen}");
        assert_eq!(seen["latest_request"], latest);
        assert_eq!(seen["turns"], later.len() + 1);
        assert!(seen["next_step"].is_null() && seen.get("truncated").is_none());
        let task = seen["task"].as_str().unwrap();
        assert_eq!(t.json(&["resume", task, "--json"])[goal], GOAL);

        // The command it is given works as printed.
        let entries = if later.is_empty() {
            assert!(seen.get("history").is_none());
            assert_eq!(seen["reported_reply"], reply);
            t.json(&["resume", task, "--timeline", "--json"])
        } else {
            let command = shell_words::split(seen["history"].as_str().unwrap()).unwrap();
            let mut c = t.cmd_at(&t.repo, BRAIN);
            let output = c.args(&command[1..]).output().unwrap();
            serde_json::from_slice(&output.stdout).unwrap()
        };
        assert_eq!(entries["dropped"], 0);
        let entries = entries["timeline"].as_array().unwrap();
        assert_eq!(entries.len(), later.len() + 1);
        assert_eq!(entries[0]["request"], GOAL);
        assert_eq!(entries[0]["reply"], reply);
        assert_eq!(entries[0]["source"], "claude:c");
        let end = if later.last().is_some_and(|(_, reply)| reply.is_none()) {
            "pending"
        } else {
            "answered"
        };
        assert_eq!(entries.last().unwrap()["end"], end);
    }
}

// policy: timeline.read, timeline.no-next-step
#[test]
fn a_timeline_reads_well_as_text_and_only_on_request() {
    let t = Lab::new();
    t.install();
    t.start("claude", "c");
    t.prompt("claude", "c", "one", GOAL);
    t.checkpoint("claude", "c");
    t.event("claude", "c", "Stop", "one", DIAGNOSIS);
    t.prompt("claude", "c", "two", "Hold the rollout");
    for form in [&[][..], &["--markdown"]] {
        let plain = t.run(&[&["resume", "retries"], form].concat());
        assert!(plain.contains(GOAL) && !plain.contains(DIAGNOSIS));
        assert!(!plain.contains("Timeline"));
        let full = t.run(&[&["resume", "retries", "--timeline"], form].concat());
        let (_, story) = full.split_once("Timeline").unwrap();
        let places = [
            GOAL,
            DIAGNOSIS,
            "Checkpoint r1",
            "Test added",
            "Hold the rollout",
        ]
        .map(|s| story.find(s).unwrap_or_else(|| panic!("{s} in {full}")));
        assert!(places.is_sorted(), "{full}");
        assert!(!full.contains("Proceed with rollout"));
    }
    for args in [
        &["resume", "--timeline"][..],
        &["resume", "--current", "--timeline"],
        &["resume", "--open", "bogus", "--timeline"],
        &["resume", "retries", "--revision", "1", "--timeline"],
        &["resume", "missing", "--timeline"],
        &["resume", "--turns", "1"],
        &["resume", "--search", "x"],
        &["resume", "retries", "--timeline", "--search", "x"],
        &["resume", "retries", "--timeline", "--turns", "3"],
        &["resume", "retries", "--turns", "0"],
        &["resume", "retries", "--revision", "1", "--turns", "1"],
        &["resume", "--current", "--search", "x"],
        &["resume", "--open", "bogus", "--search", "x"],
        &["resume", "retries", "--transcript", "--turns", "1"],
        &["resume", "retries", "--turns", "3"],
        &["resume", "retries", "--turns", "two"],
        &["resume", "retries", "--search", ""],
    ] {
        let output = t.command().args(args).output().unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{args:?}"
        );
    }
    // The parser takes such a text for an option.
    let dash = ["resume", "retries", "--search", "-race"];
    let output = t.command().args(dash).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--search=-race"));
    t.run(&["resume", "retries", "--search=-race"]);
}

// policy: transcript.explicit-read, transcript.note, transcript.opt-in, transcript.opt-out
// policy: lookup.history
#[test]
fn only_the_transcript_read_shows_a_path() {
    let t = Lab::new();
    t.install();
    let refused = |args: &[&str]| {
        let output = t.command().args(args).output().unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{args:?}"
        );
        String::from_utf8(output.stderr).unwrap()
    };
    let allow = ["install", "--here", "--transcripts"];
    let check = ["install", "--check", "--here"];
    refused(&["install", "--transcripts"]);
    assert!(t.run(&check).contains("Transcript pointers disabled"));
    assert!(refused(&["install", "--check", "--here", "--transcripts"]).contains("off"));
    assert!(t.run(&allow).contains("hold tool output"));
    assert!(t.run(&check).contains("Transcript pointers enabled"));
    t.run(&["install", "--check", "--here", "--transcripts"]);
    t.run(&["install", "--here"]);

    // One request and no reply. The tool calls are only in the client's file.
    let file = t.dir.path().join("sessions/one.jsonl");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "{}\n").unwrap();
    let path = file.to_str().unwrap();
    for (event, body) in [
        ("SessionStart", json!({"source":"startup"})),
        (
            "UserPromptSubmit",
            json!({"prompt":"Find the cause","prompt_id":"one"}),
        ),
    ] {
        let mut body = body;
        body["transcript_path"] = json!(path);
        t.hook("claude", "c", event, &t.repo, body);
    }
    let args = t.offer("codex", "x", &t.repo, "continue");
    assert!(!args.join(" ").contains("one.jsonl"));
    let seen = t.open("codex", "x", &t.repo, &args);
    assert_eq!(seen["turns"], 1);
    let follow = |command: &Value| -> Value {
        let command = shell_words::split(command.as_str().unwrap()).unwrap();
        let mut c = t.cmd_at(&t.repo, BRAIN);
        let output = c.args(&command[1..]).output().unwrap();
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let story = follow(&seen["history"]);
    let shown = follow(&story["transcript"]);
    assert_eq!(shown["about"], policy::TRANSCRIPT_NOTE);
    let [one] = &shown["transcripts"].as_array().unwrap()[..] else {
        panic!("{shown}")
    };
    assert_eq!(one["path"], path);
    assert_eq!(one["source"], "claude:c");
    assert_eq!((&one["exists"], &one["size"]), (&json!(true), &json!(3)));

    let task = seen["task"].as_str().unwrap();
    let text = t.run(&["resume", task, "--transcript"]);
    assert!(text.contains(path) && text.contains(policy::TRANSCRIPT_NOTE));
    assert!(text.contains("3 bytes"));
    let mut current = t.command();
    current.env("CLAUDE_CODE_SESSION_ID", "c");
    let current = current.args(["resume", "--current", "--json"]).output();
    let mut others = vec![
        seen.to_string(),
        story.to_string(),
        String::from_utf8(current.unwrap().stdout).unwrap(),
    ];
    for read in [
        &["resume"][..],
        &["resume", "--json"],
        &["resume", task],
        &["resume", task, "--json"],
        &["resume", task, "--markdown"],
        &["resume", task, "--timeline"],
        &["resume", task, "--timeline", "--markdown"],
    ] {
        others.push(t.run(read));
    }
    for other in others {
        assert!(!other.contains("one.jsonl"), "{other}");
    }
    for form in ["--markdown", "--timeline", "--current"] {
        refused(&["resume", task, "--transcript", form]);
    }
    refused(&["resume", "--transcript"]);

    let off = ["uninstall", "--here", "--transcripts"];
    assert!(t.run(&off).contains("erased"));
    t.run(&check);
    assert!(refused(&["resume", task, "--transcript"]).contains("off"));
    let story = t.json(&["resume", task, "--timeline", "--json"]);
    assert!(story.get("transcript").is_none());
    assert_eq!(story["latest_request"], "Find the cause");
}

// policy: outline.commands, outline.turns, search.hits
#[test]
fn the_commands_of_an_outline_work_as_printed() {
    let t = Lab::new();
    t.install();
    t.start("claude", "c");
    let long = "Look at the timer. ".repeat(200);
    for turn in 1..=20 {
        let id = turn.to_string();
        t.prompt("claude", "c", &id, &format!("Ask {turn}. {long}"));
        t.event("claude", "c", "Stop", &id, &format!("Told {turn}. {long}"));
    }
    t.prompt("claude", "c", "21", "One more");
    let current = t
        .command()
        .env("CLAUDE_CODE_SESSION_ID", "c")
        .args(["resume", "--current", "--json"])
        .output()
        .unwrap();
    let current: Value = serde_json::from_slice(&current.stdout).unwrap();
    // Exactly as printed, but with the binary under test.
    let run = |command: &Value| {
        let mut words = shell_words::split(command.as_str().unwrap()).unwrap();
        assert_eq!(words.remove(0), "brain");
        let output = t
            .cmd_at(&t.repo, support::BRAIN)
            .args(&words)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let outline: Value = serde_json::from_str(&run(&current["history"])).unwrap();
    assert_eq!(outline["outline"], true);
    let entry = &outline["timeline"][4];
    assert_eq!(entry["turn"], 5);
    let whole: Value = serde_json::from_str(&run(&entry["read"])).unwrap();
    let request = whole["timeline"][0]["request"].as_str().unwrap();
    assert!(request.starts_with("Ask 5. "));
    let pages = outline["pages"].as_array().unwrap();
    assert!(pages.len() > 1);
    let printed = pages.iter().map(run).collect::<String>();
    let full: Value = serde_json::from_str(&run(&outline["full"])).unwrap();
    assert!(full["rest"].is_string());
    let task = current["task"].as_str().unwrap();
    for turn in 1..=20 {
        assert_eq!(printed.matches(&format!("\"Ask {turn}. ")).count(), 1);
    }

    for form in [&[][..], &["--markdown"]] {
        let text = |args: &[&str]| t.run(&[args, form].concat());
        let first = text(&["resume", task, "--timeline"]);
        assert!(first.contains("Outline") && first.contains("turn 5"));
        assert!(first.contains("s1 claude:c") && !first.contains("--json"));
        // Follow the pages as a reader of the text would.
        let mut all = first.clone();
        let mut page = first.clone();
        let mut count = 1;
        while let Some((_, rest)) = page.split_once("The next page: ") {
            let command = json!(rest.lines().next().unwrap());
            assert!(first.contains(command.as_str().unwrap()), "{first}");
            page = run(&command);
            all.push_str(&page);
            count += 1;
        }
        assert!(count > 1);
        for turn in 1..=20 {
            assert_eq!(all.matches(&format!("Ask {turn}. ")).count(), 1);
        }
        let read = first.lines().find_map(|l| l.trim().strip_prefix("read "));
        let whole = run(&json!(read.unwrap().trim()));
        assert!(whole.contains("Told 1. "));
        let shown = text(&["resume", task, "--turns", "2-20"]);
        assert!(shown.contains("Ask 2.") && shown.contains("The rest: brain "));
        let shown = text(&["resume", task, "--search", "TOLD 7"]);
        assert!(
            shown.contains("Turn 7") && shown.contains("Told 7."),
            "{shown}"
        );
        let shown = text(&["resume", task, "--search", "nothing"]);
        assert!(shown.contains("not found in what is stored"), "{shown}");
        assert!(shown.contains("Checkpoints are not searched"), "{shown}");
    }
}
