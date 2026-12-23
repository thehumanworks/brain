//! The hooks that run on every tool call, as the installed commands.
#[allow(dead_code)]
mod support;
use brain::policy;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Output, Stdio},
};
use support::{AGENTS, Lab};

fn started(t: &Lab, agent: &str) {
    t.start(agent, "out");
    t.prompt(agent, "out", "one", "Fix the timer");
}

fn tools(t: &Lab) -> Vec<Value> {
    let rows = t.json(&["resume", "--json"]);
    let task = rows[0]["task"].as_str().unwrap();
    let all = t.json(&["resume", task, "--timeline", "--json"]);
    let entries = all["timeline"].as_array().unwrap().iter();
    entries.filter(|e| e["type"] == "tool").cloned().collect()
}

/// Everything beside the journal that belongs to a trail.
fn trails(t: &Lab) -> Vec<PathBuf> {
    let files = fs::read_dir(t.db.parent().unwrap()).unwrap();
    let files = files.map(|f| f.unwrap().path());
    files
        .filter(|f| f.to_str().unwrap().contains(".trail-"))
        .collect()
}

fn raw(t: &Lab, agent: &str, input: &[u8]) -> Output {
    let mut child = t
        .command()
        .args(["_trail", agent])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Brain stops reading an event that is too large.
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

// policy: trail.events, trail.fields, trail.no-output, trail.outside
#[test]
fn each_client_reports_what_it_knows() {
    let secret = "PRIVATE";
    for agent in AGENTS {
        let t = Lab::new();
        t.install();
        started(&t, agent);
        let path = |name: &str| t.repo.join(name).to_str().unwrap().to_owned();
        let call = |event: &str, tool: &str, id: &str, input: Value, more: Value| {
            let mut body = json!({"tool_name":tool,"tool_input":input,"tool_use_id":id});
            let turn = if agent == "claude" {
                "prompt_id"
            } else {
                "turn_id"
            };
            body[turn] = json!("one");
            body.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            assert_eq!(t.hook(agent, "out", event, &t.repo, body), "");
        };
        let shell = if agent == "pi" { "bash" } else { "Bash" };
        let command = |s: &str| json!({"command":s,"description":secret});
        call("PreToolUse", shell, "a", command("make"), json!({}));
        let none = json!({});
        match agent {
            "claude" => {
                let output =
                    json!({"tool_response":{"stdout":secret,"stderr":secret,"interrupted":false}});
                call("PostToolUse", shell, "a", command("make"), output);
                let failed = json!({"error":format!("Exit code 2\n{secret}"),"is_interrupt":false});
                call(
                    "PostToolUseFailure",
                    shell,
                    "b",
                    command("make test"),
                    failed,
                );
                let waits = json!({"tool_response":{"stdout":"","backgroundTaskId":"x"}});
                call("PostToolUse", shell, "c", command("serve"), waits);
                let edit = |name: &str| json!({"file_path":path(name),"new_string":secret,"content":secret});
                call("PostToolUse", "Edit", "d", edit("retry.txt"), none.clone());
                call(
                    "PostToolUse",
                    "Write",
                    "e",
                    edit("new/file.rs"),
                    none.clone(),
                );
                call(
                    "PostToolUse",
                    "NotebookEdit",
                    "f",
                    json!({"notebook_path":path("a.ipynb")}),
                    none,
                );
                let outside = json!({"file_path":format!("/{secret}/x")});
                call("PostToolUse", "Write", "g", outside, json!({}));
            }
            "codex" => {
                let output = json!({"tool_response":format!("{secret} exit code 1")});
                call("PostToolUse", shell, "a", command("make"), output.clone());
                let patch = format!(
                    "*** Begin Patch\n*** Update File: retry.txt\n*** Move to: moved.txt\n-*** Add File: {secret}\n*** Add File: {}\n+{secret}\n*** End Patch",
                    path("new/file.rs")
                );
                call("PostToolUse", "apply_patch", "d", command(&patch), output);
                // A patch inside a command starts as one and ends as the other.
                let patch = format!("*** Begin Patch\n*** Delete File: old.txt\n-{secret}\n");
                let shell_patch = format!("apply_patch <<'EOF'\n{patch}EOF");
                call("PreToolUse", shell, "p", command(&shell_patch), none);
                let parent = json!({"parent_tool_use_id":"p"});
                call(
                    "PostToolUse",
                    "apply_patch",
                    "exec-1",
                    command(&patch),
                    parent,
                );
            }
            _ => {
                call(
                    "PostToolUse",
                    shell,
                    "a",
                    command("make"),
                    json!({"exit_code":0}),
                );
                call(
                    "PostToolUseFailure",
                    shell,
                    "b",
                    command("make test"),
                    json!({"exit_code":2}),
                );
                call(
                    "PostToolUseFailure",
                    shell,
                    "c",
                    command("serve"),
                    none.clone(),
                );
                call(
                    "PostToolUse",
                    "edit",
                    "d",
                    json!({"path":"retry.txt"}),
                    none.clone(),
                );
                call(
                    "PostToolUse",
                    "write",
                    "e",
                    json!({"path":path("new/file.rs")}),
                    none,
                );
            }
        }
        // Not for these, even if a client sends them.
        call(
            "PostToolUse",
            "Read",
            "r",
            json!({"file_path":path("read")}),
            json!({}),
        );
        call(
            "PostToolUse",
            "mcp__x__write",
            "m",
            json!({"path":path("mcp")}),
            json!({}),
        );
        let seen: Vec<_> = tools(&t)
            .into_iter()
            .map(|e| {
                assert_eq!(e["source"], format!("{agent}:out"));
                assert!(e["at"].as_i64().unwrap() > 0);
                let what = e["command"]
                    .as_str()
                    .map_or(e["files"].to_string(), String::from);
                let end = if e["outside"] == true { " outside" } else { "" };
                format!("{} {what} {} {}{end}", e["tool"], e["phase"], e["exit"]).replace('"', "")
            })
            .collect();
        let expected: &[&str] = match agent {
            "claude" => &[
                "Bash make ok unknown",
                "Bash make test failed 2",
                "Bash serve started null",
                "Edit [retry.txt] ok null",
                "Write [new/file.rs] ok null",
                "NotebookEdit [a.ipynb] ok null",
                "Write null ok null outside",
            ],
            "codex" => &[
                "Bash make ended unknown",
                "apply_patch [retry.txt,moved.txt,new/file.rs] ok null",
                "apply_patch [old.txt] ok null",
            ],
            _ => &[
                "bash make ok 0",
                "bash make test failed 2",
                "bash serve failed unknown",
                "edit [retry.txt] ok null",
                "write [new/file.rs] ok null",
            ],
        };
        assert_eq!(seen, expected, "{agent}");
        for file in trails(&t) {
            assert!(!fs::read_to_string(file).unwrap().contains(secret));
        }
        let rows = t.json(&["resume", "--json"]);
        let task = rows[0]["task"].as_str().unwrap();
        let text = t.run(&["resume", task, "--timeline"]);
        assert!(
            text.contains("make") && text.contains("Files edited"),
            "{text}"
        );
        assert!(!text.contains(secret) && !text.contains("Continued without"));
    }
}

/// Claude Code and Codex block a tool on exit code 2 and act on JSON from a hook.
// policy: trail.files-source
#[test]
fn a_checkpoint_says_which_edited_files_it_does_not_track() {
    let t = Lab::new();
    t.install();
    started(&t, "claude");
    let edit = json!({"hook_event_name":"PostToolUse","session_id":"out","cwd":t.repo,
        "prompt_id":"one","tool_use_id":"a","tool_name":"Edit",
        "tool_input":{"file_path":t.repo.join("retry.txt")}});
    raw(&t, "claude", edit.to_string().as_bytes());
    let save = |more: &[&str]| {
        let args = ["checkpoint", "retries", "--source", "claude:out"];
        let text = ["--progress", "Edited", "--next", "Test"];
        t.run(&[&args[..], &text, more].concat())
    };
    fs::write(t.repo.join("retry.txt"), "1").unwrap();
    let said = save(&["--goal", "Fix retries"]);
    assert!(said.starts_with("retries r1 · active\n"));
    assert!(
        said.contains(&format!(
            "not named with --file: retry.txt\n{}\n",
            policy::NO_FILES
        )),
        "{said}"
    );
    fs::write(t.repo.join("retry.txt"), "2").unwrap();
    let shown = t.run(&["resume", "retries"]);
    assert!(
        shown.contains("Edited, not named   retry.txt (changed since)\n"),
        "{shown}"
    );
    assert!(!shown.contains("Next check"));
    let said = save(&["--expect", "1", "--json"]);
    let said: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(
        said["files_from_trail"],
        json!({"files":["retry.txt"],"more":0})
    );
    assert_eq!(said["files"], json!([]));
    assert_eq!(said["warning"], policy::NO_FILES);
    let said = save(&["--expect", "2", "--file", "retry.txt"]);
    assert_eq!(said, "retries r3 · active\n");
}

// policy: trail.silent
#[test]
fn a_tool_hook_never_speaks_fails_or_pauses_capture() {
    let t = Lab::new();
    t.install();
    for agent in AGENTS {
        started(&t, agent);
        let good = json!({"hook_event_name":"PreToolUse","session_id":"out","cwd":t.repo,
            "turn_id":"one","origin":"interactive","tool_name":"Bash","tool_input":{"command":"ls"}});
        let mut inputs: Vec<Vec<u8>> = [
            "",
            "{",
            "null",
            "[]",
            "7",
            "\"x\"",
            "{}",
            "\u{0}",
            "{\"hook_event_name\":\"PreToolUse\"}",
        ]
        .map(|s| s.as_bytes().to_vec())
        .into();
        inputs.push(vec![0xff; 100]);
        inputs.push("[".repeat(100_000).into_bytes());
        let mut huge = good.clone();
        huge["tool_response"] = json!("x".repeat(policy::TOOL_EVENT_LIMIT));
        inputs.push(huge.to_string().into_bytes());
        for key in good.as_object().unwrap().keys() {
            let mut missing = good.clone();
            missing.as_object_mut().unwrap().remove(key);
            inputs.push(missing.to_string().into_bytes());
            for wrong in [
                json!(null),
                json!(3),
                json!([1]),
                json!({"a":{}}),
                json!("\n../\u{0}"),
            ] {
                let mut body = good.clone();
                body[key] = wrong;
                inputs.push(body.to_string().into_bytes());
            }
        }
        for input in inputs {
            let output = raw(&t, agent, &input);
            let shown = String::from_utf8_lossy(&input[..input.len().min(200)]).into_owned();
            assert_eq!(output.status.code(), Some(0), "{agent} {shown}");
            assert!(
                output.stdout.is_empty() && output.stderr.is_empty(),
                "{output:?} {shown}"
            );
        }
        // A larger event than a prompt may be, such as a Write, is still recorded.
        let count = tools(&t).len();
        let tool = if agent == "pi" { "bash" } else { "Bash" };
        let mut big = good.clone();
        big["tool_name"] = json!(tool);
        big["tool_use_id"] = json!("big");
        big["tool_response"] = json!("x".repeat(policy::EVENT_LIMIT));
        assert!(raw(&t, agent, big.to_string().as_bytes()).status.success());
        assert_eq!(tools(&t).len(), count + 1);

        // Damage costs only the lines it touches.
        for file in trails(&t) {
            let mut file = fs::OpenOptions::new().append(true).open(file).unwrap();
            file.write_all(b"{\"tool\":\"Bash\",\"at\":1\n\xff\xfe\n[]\n{\"tool\":")
                .unwrap();
        }
        big["tool_use_id"] = json!("next");
        assert!(raw(&t, agent, big.to_string().as_bytes()).status.success());
        assert_eq!(tools(&t).len(), count + 2);

        // Nowhere to write.
        for file in trails(&t) {
            fs::remove_file(&file).unwrap();
            fs::create_dir(&file).unwrap();
        }
        let output = raw(&t, agent, big.to_string().as_bytes());
        assert!(output.status.success() && output.stderr.is_empty());
        for file in trails(&t) {
            fs::remove_dir(file).unwrap();
        }
        t.event(agent, "out", "Stop", "one", "Done");
        t.run(&["install", "--here"]);
    }
    let marked = fs::read_dir(t.db.parent().unwrap()).unwrap();
    let marked = marked.map(|f| f.unwrap().file_name().into_string().unwrap());
    assert!(!marked.into_iter().any(|name| name.contains(".gap-")));
}

// policy: trail.lock-free
#[test]
fn a_tool_hook_does_not_need_the_journal() {
    use std::os::unix::fs::PermissionsExt;
    let t = Lab::new();
    t.install();
    started(&t, "codex");
    let journal = t.db.with_file_name("data.tasks");
    let aside = t.db.with_file_name("aside");
    assert!(journal.is_file());
    let [trail] = &trails(&t)[..] else { panic!() };
    assert_eq!(
        trail.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Not even a journal that is no database gets in the way.
    fs::rename(&journal, &aside).unwrap();
    fs::write(&journal, "not a database").unwrap();
    let body = json!({"hook_event_name":"PreToolUse","session_id":"out","cwd":t.repo,"turn_id":"one",
        "tool_use_id":"a","tool_name":"Bash","tool_input":{"command":"sleep 9"}});
    assert!(
        raw(&t, "codex", body.to_string().as_bytes())
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&journal).unwrap(), "not a database");
    fs::rename(&aside, &journal).unwrap();
    let seen = tools(&t);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["command"], "sleep 9");

    // Nor does another writer that holds the journal. A hook that waited would
    // give up without an entry or run into its client's timeout.
    let mut db = rusqlite::Connection::open(&journal).unwrap();
    let lock = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Exclusive)
        .unwrap();
    let mut body = body;
    body["tool_use_id"] = json!("b");
    body["tool_input"]["command"] = json!("sleep 8");
    let begun = std::time::Instant::now();
    raw(&t, "codex", body.to_string().as_bytes());
    let took = begun.elapsed();
    lock.commit().unwrap();
    assert_eq!(tools(&t).len(), 2);
    assert!(took < policy::LOCK_BUDGET, "{took:?}");
}

// policy: trail.silent
#[test]
fn a_tool_hook_is_silent_about_bad_arguments() {
    let t = Lab::new();
    t.install();
    started(&t, "codex");
    let cases: [&[&str]; 8] = [
        &["_trail"],
        &["_trail", "nope"],
        &["_trail", "codex", "--bogus"],
        &["_trail", "--help"],
        &["_trail", "codex", "more"],
        &["--db", "", "_trail", "codex"],
        &["--db=/proc/none/x", "_trail", "codex"],
        &["--db", "/proc/none/x", "_trail", "codex"],
    ];
    for args in cases {
        let output = t.command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert!(
            output.stdout.is_empty() && output.stderr.is_empty(),
            "{args:?}"
        );
    }
    use std::os::unix::ffi::OsStrExt;
    let odd = std::ffi::OsStr::from_bytes(b"\xff");
    let output = t.command().arg("_trail").arg(odd).output().unwrap();
    assert!(output.status.success() && output.stderr.is_empty());
}

// policy: trail.outside
#[test]
fn a_text_timeline_names_what_it_cannot_show() {
    let t = Lab::new();
    t.install();
    started(&t, "claude");
    let edit = json!({"hook_event_name":"PostToolUse","session_id":"out","cwd":t.repo,
        "prompt_id":"one","tool_use_id":"a","tool_name":"Edit",
        "tool_input":{"file_path":t.repo.join("DB_PASSWORD=x")}});
    raw(&t, "claude", edit.to_string().as_bytes());
    let rows = t.json(&["resume", "--json"]);
    let text = t.run(&["resume", rows[0]["task"].as_str().unwrap(), "--timeline"]);
    assert!(
        text.contains("\n  a file whose name was left out\n"),
        "{text}"
    );
}
