//! Exercise the public CLI and actual files in disposable homes. Every invocation
//! has a fresh environment so host agent directories and databases cannot leak in.
use brain::policy;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::{TempDir, tempdir};

const PI: &str = ".pi/agent/extensions/brain-brief.ts";
const CLAUDE: &str = ".claude/settings.json";
const CODEX: &str = ".codex/hooks.json";
const CONFIG: &str = ".codex/config.toml";

struct Home(TempDir);

impl Home {
    fn new() -> Self {
        Self(tempdir().unwrap())
    }

    fn file(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.file(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.file(path)).unwrap()
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.read(path)).unwrap()
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_brain"));
        cmd.env_clear()
            .env("HOME", self.0.path())
            .current_dir(self.0.path());
        cmd
    }

    fn run(&self, args: &[&str]) -> String {
        run(self.command().args(args), true)
    }

    fn fails(&self, args: &[&str]) -> String {
        run(self.command().args(args), false)
    }
}

fn run(cmd: &mut Command, success: bool) -> String {
    let output = cmd.output().unwrap();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(output.status.success(), success, "{cmd:?} {text}");
    text
}

fn argv(hook: &Value) -> Vec<String> {
    shell_words::split(hook["command"].as_str().unwrap()).unwrap()
}

// policy: events.claude, events.codex, trail.events
#[test]
fn install_check_repeat_and_remove_all() {
    let home = Home::new();
    let all = ["install", "--claude", "--codex", "--pi"];
    assert!(
        home.fails(&["install", "--check"])
            .contains("no clients detected")
    );
    home.fails(&["install", "--check", "--claude", "--codex", "--pi"]);
    assert!(!home.file(".claude").exists() && !home.file(".agents").exists());
    let said = home.run(&all);
    let new = policy::hook_events("codex").len() + policy::tool_hooks("codex").len();
    assert!(said.contains(&format!("hook commands: {new}. ")) && said.contains("/hooks"));
    assert!(!home.run(&all).contains("hook commands"), "nothing is new");
    let skills = [".claude/skills", ".codex/skills", ".pi/agent/skills"];
    for root in skills {
        for name in ["brain-resume", "brain-checkpoint"] {
            let path = format!("{root}/{name}/SKILL.md");
            let source = Path::new("skills").join(name).join("SKILL.md");
            let installed = home.read(&path);
            assert!(installed.starts_with(&format!("---\nname: {name}\ndescription: ")));
            assert_eq!(installed, fs::read_to_string(source).unwrap());
        }
    }
    for (agent, file) in [("claude", CLAUDE), ("codex", CODEX)] {
        let data = home.json(file);
        let hooks = data["hooks"].as_object().unwrap();
        let tools = policy::tool_hooks(agent);
        assert_eq!(hooks.len(), policy::hook_events(agent).len() + tools.len());
        for (event, matcher) in tools {
            let groups = hooks[*event].as_array().unwrap();
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0]["matcher"], *matcher);
            assert_eq!(&argv(&groups[0]["hooks"][0])[1..], ["_trail", agent]);
        }
        assert_eq!(hooks.contains_key("StopFailure"), agent == "claude");
        for event in ["SessionStart", "UserPromptSubmit", "Stop", "Interrupt"] {
            let hook = &hooks[event][0]["hooks"][0];
            assert_eq!(hook["type"], "command");
            let words = argv(hook);
            assert!(Path::new(&words[0]).is_absolute());
            assert_eq!(&words[1..], ["_hook", agent]);
        }
    }
    assert!(!home.file(CONFIG).exists());
    let extension = home.read(PI);
    assert!(extension.contains("const ARGS = [\"_hook\",\"pi\"];"));
    assert!(extension.contains("const BRAIN = \"/"));
    let saved = [CLAUDE, CODEX, PI].map(|name| {
        let path = home.file(name);
        fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        path
    });
    assert_eq!(home.run(&["install", "--quiet"]), "");
    home.run(&["install", "--check"]);
    for path in saved {
        assert_eq!(
            path.metadata().unwrap().modified().unwrap(),
            std::time::SystemTime::UNIX_EPOCH
        );
    }
    home.run(&["uninstall"]);
    assert_eq!(home.json(CLAUDE), json!({}));
    assert_eq!(home.json(CODEX), json!({}));
    assert!(!home.file(PI).exists());
    for root in skills {
        assert!(!home.file(&format!("{root}/brain-resume")).exists());
    }
    assert_eq!(home.run(&["uninstall", "--quiet"]), "");
    home.fails(&["install", "--check"]);
}

#[test]
fn explicit_overrides_and_shell_metacharacters() {
    let home = Home::new();
    let custom = |args: &[&str], ok| {
        run(
            home.command()
                .env("CLAUDE_CONFIG_DIR", home.file("cc"))
                .env("CODEX_HOME", home.file("cx"))
                .env("PI_CODING_AGENT_DIR", home.file("p"))
                .args(args),
            ok,
        )
    };
    let db = "with ' spaces $(echo ignored) \"í\"";
    custom(
        &["--db", db, "install", "--claude", "--pi", "--codex"],
        true,
    );
    let absolute = home.0.path().canonicalize().unwrap().join(db);
    let absolute = absolute.to_str().unwrap();
    for (file, agent) in [("cc/settings.json", "claude"), ("cx/hooks.json", "codex")] {
        let words = argv(&home.json(file)["hooks"]["Stop"][0]["hooks"][0]);
        assert_eq!(&words[1..], ["--db", absolute, "_hook", agent]);
    }
    assert!(
        home.read("p/extensions/brain-brief.ts")
            .contains(&json!(["--db", absolute, "_hook", "pi"]).to_string())
    );
    for dir in ["cc", "cx", "p"] {
        assert!(
            home.file(&format!("{dir}/skills/brain-resume/SKILL.md"))
                .is_file()
        );
    }
    for untouched in [".claude", ".codex", ".pi", ".agents", db] {
        assert!(!home.file(untouched).exists());
    }
    custom(&["--db", "other", "install", "--check"], false);
    custom(&["--db", db, "install", "--check"], true);
    custom(&["install", "--check"], true);
    custom(&["uninstall"], true);
    assert_eq!(home.json("cx/hooks.json"), json!({}));
}

#[test]
fn migrates_exact_legacy_entries_retaining_custom_db_and_unrelated_settings() {
    let home = Home::new();
    let command = "'/old tools/brain' --db '/my db' brief --hook";
    let old = json!({"command": command, "type":"command","timeout":5});
    let other = json!({"hooks":[{"type":"command", "command":"brain brief --hook | something"}]});
    let legacy = json!({"matcher":"^(startup|clear)$","hooks":[old]});
    let config = "[features]\nhooks = true\n[hooks.state]\nsaved = 'user choice'\n";
    home.write(CONFIG, config);
    let original = json!({"model":"naïve","permissions":{"allow":["Bash(ls:*)"]},
        "hooks":{"Stop":[other],"SessionStart":[other],"UserPromptSubmit":[other]}});
    let mut settings = original.clone();
    settings["hooks"]["SessionStart"]
        .as_array_mut()
        .unwrap()
        .push(legacy);
    settings["hooks"]["UserPromptSubmit"][0]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(old);
    let before = serde_json::to_string_pretty(&settings).unwrap();
    let before = before
        .lines()
        .map(|line| {
            format!(
                "{}{}",
                " ".repeat(line.len() - line.trim_start().len()),
                line
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    home.write(CLAUDE, &before);
    home.write(CODEX, &before);
    let pi = include_str!("fixtures/install/pi-v0.3.txt")
        .replace("|| \"brain\";", "|| \"/old tools/brain\";")
        .replace(
            "[\"brief\", \"--hook\"]",
            "[\"--db\", \"/my db\", \"brief\", \"--hook\"]",
        );
    home.write(PI, &pi);
    home.run(&["install"]);
    for file in [CLAUDE, CODEX] {
        let text = home.read(file);
        assert!(text.starts_with("{\n    \"model\": \"naïve\""));
        assert!(!text.ends_with('\n'));
        let installed = home.json(file);
        let group = &installed["hooks"]["SessionStart"][1];
        assert!(group.get("matcher").is_none());
        assert_eq!(&argv(&group["hooks"][0])[1..4], ["--db", "/my db", "_hook"]);
        assert!(!text.contains("/old tools"));
    }
    assert!(
        home.read(PI)
            .contains("[\"--db\",\"/my db\",\"_hook\",\"pi\"]")
    );
    home.run(&["install", "--check"]);
    home.run(&["uninstall"]);
    assert_eq!(home.read(CONFIG), config);
    assert_eq!(home.json(CLAUDE), original);
    assert_eq!(home.json(CODEX), original);
}

/// The exact files 0.4.0 installed, which differ from the current ones.
#[test]
fn replaces_unedited_files_from_the_previous_release() {
    let old = [
        (
            ".pi/agent/skills/brain-resume/SKILL.md",
            include_str!("fixtures/install/brain-resume-v0.4.txt"),
        ),
        (
            ".pi/agent/skills/brain-checkpoint/SKILL.md",
            include_str!("fixtures/install/brain-checkpoint-v0.4.txt"),
        ),
    ];
    let extension = |text: &str, args: Value| {
        let marker = "const BRAIN = \"brain\";\nconst ARGS = [\"_hook\", \"pi\"];";
        assert!(text.contains(marker));
        text.replace(
            marker,
            &format!("const BRAIN = \"/old/bin/brain\";\nconst ARGS = {args};"),
        )
    };
    let v04 = include_str!("fixtures/install/pi-v0.4.txt");
    let v05 = include_str!("fixtures/install/pi-v0.5.txt");
    let plain = extension(v04, json!(["_hook", "pi"]));
    for (pi, args) in [
        (&plain, json!(["_hook", "pi"])),
        (
            &extension(v04, json!(["--db", "/my db", "_hook", "pi"])),
            json!(["--db", "/my db", "_hook", "pi"]),
        ),
        (
            &extension(v05, json!(["_hook", "pi"])),
            json!(["_hook", "pi"]),
        ),
    ] {
        let home = Home::new();
        home.write(PI, pi);
        for (path, text) in old {
            home.write(path, text);
        }
        assert!(
            home.fails(&["install", "--check", "--pi"])
                .contains("out of date")
        );
        home.run(&["install", "--pi"]);
        let now = home.read(PI);
        assert!(now.contains(&format!("const ARGS = {args};")) && !now.contains("/old/bin"));
        assert!(now.contains("const HALF = 65536;"));
        for (path, text) in old {
            assert_ne!(home.read(path), text);
        }
        home.run(&["install", "--check", "--pi"]);
    }
    // 0.4.0 had no hooks for tools. Codex trusts by position, so the ones it
    // knows must stay where they are.
    for (agent, file) in [("claude", CLAUDE), ("codex", CODEX)] {
        let home = Home::new();
        let install = format!("--{agent}");
        home.run(&["install", &install]);
        let current = home.json(file);
        let mut old = current.clone();
        for (event, _) in policy::tool_hooks(agent) {
            old["hooks"].as_object_mut().unwrap().shift_remove(*event);
        }
        let other = json!({"matcher":"Bash","hooks":[{"type":"command","command":"audit"}]});
        old["hooks"]["PreToolUse"] = json!([other]);
        home.write(file, &old.to_string());
        home.fails(&["install", "--check", &install]);
        let said = home.run(&["install", &install]);
        assert_eq!(
            said.contains("hook commands: 2. "),
            agent == "codex",
            "{said}"
        );
        let new = home.json(file);
        for event in policy::hook_events(agent) {
            assert_eq!(new["hooks"][event], old["hooks"][event]);
        }
        let before = new["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(before[0], other);
        assert_eq!(
            before[1..],
            current["hooks"]["PreToolUse"].as_array().unwrap()[..]
        );
        home.run(&["install", "--check", &install]);
        // An edited one is the user's.
        let mut edited = new.clone();
        edited["hooks"]["PostToolUse"][0]["matcher"] = json!("*");
        home.write(file, &edited.to_string());
        home.fails(&["install", &install]);
        home.write(file, &new.to_string());
        home.run(&["uninstall", &install]);
        assert_eq!(home.json(file), json!({"hooks":{"PreToolUse":[other]}}));
    }
    let home = Home::new();
    home.write(PI, &plain);
    home.run(&["uninstall", "--pi"]);
    assert!(!home.file(PI).exists());
    // Only the skills changed since 0.5.0, so nobody has to approve a hook again.
    for agent in ["claude", "codex", "pi"] {
        let home = Home::new();
        let install = format!("--{agent}");
        home.run(&["install", &install]);
        let dir = if agent == "pi" {
            ".pi/agent".into()
        } else {
            format!(".{agent}")
        };
        let hooks = match agent {
            "claude" => CLAUDE,
            "codex" => CODEX,
            _ => PI,
        };
        let before = home.read(hooks);
        if agent == "pi" {
            // 0.5.0 sent only the start of a long text.
            let old = before.replace("const HALF = 65536;", "const HALF = 4096;");
            assert_ne!(old, before);
        }
        let skill = |name: &str| format!("{dir}/skills/{name}/SKILL.md");
        let released = [
            (
                skill("brain-resume"),
                include_str!("fixtures/install/brain-resume-v0.5.txt"),
            ),
            (
                skill("brain-checkpoint"),
                include_str!("fixtures/install/brain-checkpoint-v0.5.txt"),
            ),
        ];
        let current = released.each_ref().map(|(path, _)| home.read(path));
        for (path, text) in &released {
            home.write(path, text);
        }
        let said = home.fails(&["install", "--check", &install]);
        assert!(said.contains("out of date"), "{said}");
        let said = home.run(&["install", &install]);
        assert!(!said.contains("hook commands"), "{said}");
        assert_eq!(home.read(hooks), before);
        for ((path, text), current) in released.iter().zip(&current) {
            assert_ne!(current, text);
            assert_eq!(home.read(path), *current);
        }
        // One that the user edited stays.
        let own = format!("{}Mine.\n", released[0].1);
        home.write(&released[0].0, &own);
        home.fails(&["install", &install]);
        assert_eq!(home.read(&released[0].0), own);
    }
    let edited = plain + "// local edit\n";
    home.write(PI, &edited);
    home.fails(&["install", "--pi"]);
    assert_eq!(home.read(PI), edited);
}

#[test]
fn auto_detects_only_existing_directories_and_continues_after_a_bad_config() {
    let home = Home::new();
    home.write(CLAUDE, "{broken");
    home.fails(&["install", "--claude", "--pi"]);
    assert!(home.file(PI).is_file());
    assert!(!home.file(".codex").exists());
    home.write(CLAUDE, "{}");
    home.run(&["install"]);
    home.run(&["install", "--check"]);
    assert!(!home.file(".codex").exists());
    assert!(!home.file(".agents").exists());
}

#[test]
fn invalid_or_disabled_settings_are_never_rewritten() {
    let home = Home::new();
    for bad in [
        "{ invalid json",
        "[]",
        r#"{"disableAllHooks":true}"#,
        r#"{"hooks":{"SessionStart":{}}}"#,
        r#"{"hooks":{"StopFailure":false}}"#,
        r#"{"hooks":{"Interrupt":[{"hooks":{}}]}}"#,
        r#"{"hooks":[]}"#,
        r#"{"preferences":[{"mode":"x","mode":"y"}]}"#,
    ] {
        home.write(CLAUDE, bad);
        home.fails(&["install", "--claude"]);
        assert_eq!(home.read(CLAUDE), bad);
        assert!(!home.file(".claude/skills").exists());
    }
    for text in [
        "[features]\nhooks = false\n[hooks.state]\nuser = 'never touch'\n",
        "features.codex_hooks = false\n",
        "features = { hooks = false }\n",
        "broken [\n",
    ] {
        home.write(CONFIG, text);
        home.fails(&["install", "--codex"]);
        assert_eq!(home.read(CONFIG), text);
        assert!(!home.file(CODEX).exists());
    }
    home.write(CONFIG, "features.hooks = true\n");
    home.run(&["install", "--codex"]);
    home.write(CONFIG, "features.hooks = false\n");
    home.fails(&["install", "--check", "--codex"]);
    home.run(&["uninstall", "--codex"]);
    assert_eq!(home.read(CONFIG), "features.hooks = false\n");
}

#[test]
fn leaves_edited_hooks_skills_and_extensions_alone() {
    let home = Home::new();
    home.run(&["install", "--claude", "--pi"]);
    let mut settings = home.json(CLAUDE);
    settings["hooks"]["SessionStart"][0]["hooks"][0]["timeout"] = json!(9);
    settings["hooks"]["Stop"][0]["matcher"] = json!("custom");
    let edited = settings.to_string();
    home.write(CLAUDE, &edited);
    let extension = home.read(PI) + "// local edit\n";
    home.write(PI, &extension);
    let skill = ".pi/agent/skills/brain-checkpoint/SKILL.md";
    let other = ".pi/agent/skills/brain-resume/notes.txt";
    home.write(skill, "local directions");
    home.write(other, "user notes");
    for action in [["install", "--claude"], ["install", "--pi"]] {
        home.fails(&action);
    }
    home.fails(&["install", "--check", "--pi"]);
    assert_eq!(home.read(PI), extension);
    assert_eq!(home.read(CLAUDE), edited);
    home.run(&["uninstall"]);
    assert_eq!(home.read(PI), extension);
    assert_eq!(home.read(other), "user notes");
    assert_eq!(home.read(skill), "local directions");
    let remaining = home.json(CLAUDE);
    assert_eq!(remaining["hooks"].as_object().unwrap().len(), 2);
    for event in ["SessionStart", "Stop"] {
        assert_eq!(remaining["hooks"][event], settings["hooks"][event]);
    }
    assert!(!home.file(".pi/agent/skills/brain-resume/SKILL.md").exists());
    assert!(!home.file(".claude/skills/brain-resume/SKILL.md").exists());
}

#[test]
fn detects_stale_skills_and_refuses_to_replace_custom_files() {
    let home = Home::new();
    let path = ".claude/skills/brain-resume/SKILL.md";
    home.write(path, "custom");
    home.fails(&["install", "--claude"]);
    assert_eq!(home.read(path), "custom");
    assert!(!home.file(CLAUDE).exists());
    fs::remove_file(home.file(path)).unwrap();
    home.run(&["install", "--claude"]);
    home.write(path, "custom");
    home.fails(&["install", "--check", "--claude"]);
    home.fails(&["install", "--claude"]);
    assert_eq!(home.read(path), "custom");
}

#[test]
fn checks_disagreeing_database_pins_without_overwriting_them() {
    let home = Home::new();
    home.run(&["--db", "one", "install", "--claude"]);
    home.run(&["--db", "two", "install", "--pi"]);
    let before = [home.read(CLAUDE), home.read(PI)];
    home.fails(&["install", "--check"]);
    home.fails(&["install", "--claude", "--pi", "--here"]);
    assert_eq!([home.read(CLAUDE), home.read(PI)], before);
    home.run(&["--db", "common", "install"]);
    home.run(&["--db", "common", "install", "--check"]);
    let mut split = home.json(CLAUDE);
    let command = &mut split["hooks"]["Stop"][0]["hooks"][0]["command"];
    *command = json!(command.as_str().unwrap().replace("/common", "/other"));
    home.write(CLAUDE, &split.to_string());
    home.fails(&["install", "--claude"]);
    assert_eq!(home.json(CLAUDE), split);
    home.run(&["--db", "common", "install", "--claude"]);
    home.run(&["install", "--check"]);
}

#[cfg(unix)]
#[test]
fn linked_settings_and_extensions_remain_managed_by_their_owner() {
    let home = Home::new();
    home.write("managed/config", "{}");
    for dest in [CLAUDE, PI] {
        let path = home.file(dest);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(home.file("managed/config"), &path).unwrap();
    }
    home.fails(&["install"]);
    home.fails(&["uninstall"]);
    assert!(home.file(CLAUDE).is_symlink());
    assert!(home.file(PI).is_symlink());
    assert_eq!(home.read("managed/config"), "{}");
}

#[cfg(unix)]
#[test]
fn linked_skill_does_not_delete_a_checkout_or_block_hook_removal() {
    let home = Home::new();
    home.run(&["install", "--claude"]);
    let skill = home.file(".claude/skills/brain-resume");
    let checkout = home.file("checkout");
    fs::rename(&skill, &checkout).unwrap();
    std::os::unix::fs::symlink(&checkout, &skill).unwrap();
    home.fails(&["install", "--claude"]);
    home.run(&["uninstall", "--claude"]);
    assert_eq!(home.json(CLAUDE), json!({}));
    assert!(skill.is_symlink());
    assert!(checkout.join("SKILL.md").is_file());
}

#[cfg(unix)]
#[test]
fn read_only_config_prevents_partial_install() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    home.write(CLAUDE, "{}");
    fs::set_permissions(home.file(CLAUDE), fs::Permissions::from_mode(0o444)).unwrap();
    home.fails(&["install", "--claude"]);
    assert_eq!(home.read(CLAUDE), "{}");
    assert!(!home.file(".claude/skills").exists());
}

#[cfg(unix)]
#[test]
fn enrollment_follows_the_installed_shell_commands_database() {
    use std::{io::Write, process::Stdio};

    let home = Home::new();
    let db = "data with ' and $(echo quoted)";
    home.run(&["--db", db, "install", "--claude"]);
    home.run(&["install", "--claude", "--here"]);
    home.run(&["--db", db, "install", "--check", "--here"]);
    assert!(home.file(&format!("{db}.tasks")).exists());
    assert!(!home.file(".local/share/brain/index.db.tasks").exists());
    let settings = home.json(CLAUDE);
    let invoke = |event: &str, mut input: Value| {
        let command = settings["hooks"][event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let mut proc = Command::new("sh")
            .env_clear()
            .env("HOME", home.0.path())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("CLAUDE_CODE_ENTRYPOINT", "cli")
            .current_dir(home.0.path())
            .args(["-c", command])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        input["session_id"] = json!("shell-test");
        input["hook_event_name"] = json!(event);
        input["cwd"] = json!(home.0.path());
        proc.stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let output = proc.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    invoke("SessionStart", json!({"source":"startup"}));
    invoke(
        "UserPromptSubmit",
        json!({"prompt":"Run the retry test","prompt_id":"one"}),
    );
    let reply = invoke(
        "Stop",
        json!({"last_assistant_message":"Retry failed","prompt_id":"one"}),
    );
    assert_eq!(reply.trim(), "{}");
    let notes = home.run(&["--db", db, "resume", "--json"]);
    assert!(notes.contains("Run the retry test"));
    home.run(&["uninstall", "--claude", "--here"]);
    home.fails(&["--db", db, "install", "--check", "--here"]);
}

#[test]
fn migration_leaves_watcher_files_under_their_owners_control() {
    let h = Home::new();
    let path = ".config/systemd/user/brain.service";
    h.write(path, "[Service]\nExecStart=/old/bin/brain watch\n");
    let before = h.read(path);
    assert!(
        h.run(&["install", "--codex"])
            .contains("possible legacy watcher")
    );
    assert_eq!(before, h.read(path));
}
