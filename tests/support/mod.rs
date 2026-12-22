//! Each process gets an empty environment and a disposable user profile.
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

pub const BRAIN: &str = env!("CARGO_BIN_EXE_brain");
pub const AGENTS: [&str; 3] = ["claude", "codex", "pi"];

pub struct Lab {
    pub dir: TempDir,
    pub repo: PathBuf,
    pub db: PathBuf,
}

impl Lab {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("checkout/prototype");
        fs::create_dir_all(&repo).unwrap();
        let db = dir
            .path()
            .canonicalize()
            .unwrap()
            .join("private state/data");
        let lab = Self { dir, repo, db };
        lab.git(&["init", "-q"]);
        fs::write(lab.repo.join("retry.txt"), "fallback=1").unwrap();
        lab.git(&["add", "retry.txt"]);
        lab.git(&["commit", "-qm", "initial"]);
        lab
    }

    pub fn cmd_at(&self, dir: &Path, exe: &str) -> Command {
        let mut c = Command::new(exe);
        c.current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"));
        c
    }
    pub fn git(&self, args: &[&str]) {
        let output = self
            .cmd_at(&self.repo, "git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    pub fn command(&self) -> Command {
        let mut c = self.cmd_at(&self.repo, BRAIN);
        c.arg("--db").arg(&self.db);
        c
    }

    pub fn run(&self, args: &[&str]) -> String {
        let output = self.command().args(args).output().unwrap();
        assert!(output.status.success(), "{args:?} {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    pub fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(args)).unwrap()
    }

    pub fn install(&self) {
        self.run(&["install", "--claude", "--codex", "--pi", "--here"]);
    }

    pub fn hook(&self, agent: &str, id: &str, event: &str, dir: &Path, mut body: Value) -> String {
        body["hook_event_name"] = json!(event);
        body["session_id"] = json!(id);
        body["cwd"] = json!(dir);
        let mut command = if agent == "pi" {
            // Pi's JS callbacks are exercised separately against the same stdin protocol.
            body["origin"] = json!("interactive");
            let mut cmd = self.cmd_at(dir, BRAIN);
            let verb = if event.contains("ToolUse") {
                "_trail"
            } else {
                "_hook"
            };
            cmd.arg("--db").arg(&self.db).args([verb, "pi"]);
            cmd
        } else {
            let config = if agent == "claude" {
                ".claude/settings.json"
            } else {
                ".codex/hooks.json"
            };
            let settings: Value =
                serde_json::from_slice(&fs::read(self.dir.path().join(config)).unwrap()).unwrap();
            let shell = settings["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            let parts = shell_words::split(shell).unwrap();
            assert_eq!(
                Path::new(&parts[0]).canonicalize().unwrap(),
                Path::new(BRAIN).canonicalize().unwrap()
            );
            let mut cmd = self.cmd_at(dir, &parts[0]);
            cmd.args(&parts[1..]);
            cmd
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success() && result.stderr.is_empty(),
            "{result:?}"
        );
        assert!(result.stdout.len() <= 512);
        String::from_utf8(result.stdout).unwrap()
    }

    pub fn event(&self, agent: &str, id: &str, event: &str, turn: &str, body: &str) -> String {
        let mut payload = json!({"source":"startup","prompt":body,"last_assistant_message":body});
        payload[if agent == "claude" {
            "prompt_id"
        } else {
            "turn_id"
        }] = json!(turn);
        self.hook(agent, id, event, &self.repo, payload)
    }

    pub fn start(&self, agent: &str, id: &str) {
        assert!(self.event(agent, id, "SessionStart", "", "").is_empty());
    }

    pub fn prompt(&self, agent: &str, id: &str, turn: &str, prompt: &str) -> String {
        self.event(agent, id, "UserPromptSubmit", turn, prompt)
    }

    /// What the client adds to the conversation for the first prompt of a session.
    pub fn context(&self, agent: &str, id: &str, turn: &str, prompt: &str) -> String {
        let output: Value = serde_json::from_str(&self.prompt(agent, id, turn, prompt)).unwrap();
        let text = output["hookSpecificOutput"]["additionalContext"].as_str();
        text.unwrap().into()
    }

    pub fn receive(&self, agent: &str, id: &str, cwd: &Path, prompt: &str) -> Value {
        let args = self.offer(agent, id, cwd, prompt);
        self.open(agent, id, cwd, &args)
    }

    pub fn offer(&self, agent: &str, id: &str, cwd: &Path, prompt: &str) -> Vec<String> {
        self.hook(agent, id, "SessionStart", cwd, json!({"source":"startup"}));
        let hint = self.hook(
            agent,
            id,
            "UserPromptSubmit",
            cwd,
            json!({"prompt":prompt,"turn_id":"read"}),
        );
        assert!(
            !hint.contains("fallback") && !hint.contains("rollout"),
            "{hint}"
        );
        let envelope: Value = serde_json::from_str(&hint)
            .unwrap_or_else(|_| panic!("missing offer for {agent} {id}: {hint}"));
        let line = envelope["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .lines()
            .last()
            .unwrap();
        let args = shell_words::split(line).unwrap();
        assert_eq!(args[0], "brain");
        assert_eq!(args[2], self.db.to_str().unwrap());
        assert_eq!(args[3..5], ["resume", "--open"]);
        assert_eq!(args[6], "--json");
        args
    }

    pub fn open(&self, agent: &str, id: &str, cwd: &Path, args: &[String]) -> Value {
        let output = self
            .cmd_at(cwd, BRAIN)
            .env(var(agent), id)
            .args(&args[1..])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.len() <= brain::policy::LOOKUP_LIMIT);
        serde_json::from_slice(&output.stdout).unwrap()
    }

    pub fn checkpoint(&self, agent: &str, id: &str) {
        let output = self
            .command()
            .env(var(agent), id)
            .args(["resume", "--current", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let status: Value = serde_json::from_slice(&output.stdout).unwrap();
        let turn = status["turn"].as_str().unwrap();
        self.run(&[
            "checkpoint",
            "retries",
            "--goal",
            "Verify timeout",
            "--progress",
            "Test added",
            "--next",
            "Proceed with rollout",
            "--file",
            "retry.txt",
            "--turn",
            turn,
        ]);
    }
}

pub fn var(agent: &str) -> &'static str {
    match agent {
        "codex" => "CODEX_THREAD_ID",
        "claude" => "CLAUDE_CODE_SESSION_ID",
        "pi" => "PI_SESSION_ID",
        _ => panic!("invalid agent"),
    }
}
