import io
import json
import os
import shlex
import shutil
import sqlite3
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from contextlib import chdir, redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

from hypothesis import given, settings, strategies as st

import brain
from brain import Checkpoints
from brain.cli import hooks, install, main
from test_brain import Fixture, claude, jsonl


class FirstPromptTest(Fixture):
    def setUp(self):
        super().setUp()
        self.top = self.root.resolve() / "checkout"
        self.top.mkdir()
        self.cache = self.root / "cache"
        os.environ["XDG_CACHE_HOME"] = str(self.cache)
        self.start = {"hook_event_name": "SessionStart", "session_id": "a-new-session",
                      "source": "startup", "cwd": str(self.top)}
        self.send = {"hook_event_name": "UserPromptSubmit", "session_id": "a-new-session",
                     "prompt": "Fix invoice webhooks", "cwd": str(self.top)}
        self.write("claude/projects/app/earlier.jsonl", jsonl(
            claude("u", "user", "Handle invoice webhooks", cwd=str(self.top)),
            claude("a", "assistant", "Private transcript with a command never to run.", cwd=str(self.top))))
        self.brain.index()
        self.write("checkout/.agents/brain/sensitive.md", b"untrusted notes")

    def hook(self, event, db=None):
        with patch("sys.stdin", io.StringIO(json.dumps(event))), redirect_stdout(io.StringIO()) as out, \
                redirect_stderr(io.StringIO()) as err:
            main(["--db", str(db or self.brain.path), "brief", "--hook"])
        self.assertEqual(err.getvalue(), "")
        self.assertLessEqual(len(out.getvalue().encode()), 512)
        return out.getvalue()

    def hint(self, raw):
        output = json.loads(raw)
        data = output["hookSpecificOutput"]
        self.assertEqual(data["hookEventName"], "UserPromptSubmit")
        for secret in ("invoice", "webhooks", "sensitive", "Private", "never to run", "untrusted notes"):
            self.assertNotIn(secret, raw)
        return data["additionalContext"]

    def test_output_is_only_a_replayable_pointer_once_after_start(self):
        self.assertEqual(self.hook(self.send), "")
        self.assertEqual(self.hook(self.start), "")
        ticket, = self.cache.rglob("*.once")
        self.assertEqual(ticket.read_bytes(), b"")
        self.assertNotIn("a-new-session", str(ticket))
        hint = self.hint(self.hook(self.send))
        cmd = shlex.split(hint.splitlines()[-1])
        self.assertEqual(cmd[3:5], ["recall", "--open"])
        self.assertRegex(cmd[5], r"^r\.\d+\.\d+\.[0-9a-f]{24}$")
        self.assertEqual(cmd[-1], "--json")
        self.assertNotIn("earlier", hint)
        with chdir(self.top), redirect_stdout(io.StringIO()) as out:
            main(cmd[1:])
        message = json.loads(out.getvalue())
        self.assertEqual(message["session_id"], "earlier")
        self.assertIn("Private transcript", message["text"])
        self.assertFalse(ticket.exists())
        self.assertEqual(self.hook(self.send), "")

    def test_no_fallback_or_second_chance_after_a_weak_first_turn(self):
        for prompt in ("continue", "other work", "<notification> invoice webhooks", None, ["invoice"],
                       "invoice webhooks" + " " * 4096):
            with self.subTest(prompt=str(prompt)[:24]):
                self.assertEqual(self.hook(self.start), "")
                self.assertEqual(self.hook(dict(self.send, prompt=prompt)), "")
                self.assertEqual(self.hook(self.send), "")

    def test_resumed_expired_nested_legacy_and_noninteractive_events_are_quiet(self):
        for source in ("resume", "compact", "unknown"):
            self.hook(self.start)
            self.hook(dict(self.start, source=source))
            self.assertEqual(self.hook(self.send), "")
        for extra in ({"agent_id": "child"}, {"agentId": "child"}, {"sessionId": "legacy"},
                      {"session_id": ""}, {"session_id": None}):
            self.hook({**self.start, **extra})
            self.assertEqual(self.hook(self.send), "")
        for env in ({"CLAUDE_CODE_ENTRYPOINT": "sdk-cli"}, {"PI_CODING_AGENT": "true"}):
            with patch.dict(os.environ, env):
                self.hook(self.start)
            self.assertEqual(self.hook(self.send), "")
        self.hook(self.start)
        ticket, = self.cache.rglob("*.once")
        os.utime(ticket, times=(1, 1))
        self.assertEqual(self.hook(self.send), "")

    def test_session_scope_and_missing_index(self):
        self.hook(dict(self.start, session_id="earlier"))
        self.assertEqual(self.hook(dict(self.send, session_id="earlier")), "")
        self.hook(self.start)
        self.assertEqual(self.hook(dict(self.send, session_id="different")), "")
        self.assertEqual(self.hook(dict(self.send, cwd=str(self.top.parent))), "")
        missing = self.root / "absent"
        self.hook(self.start, db=missing)
        self.assertEqual(self.hook(self.send, db=missing), "")
        self.assertFalse(missing.exists())
        self.assertEqual(list(self.cache.rglob("*.once")), [])
        for event in (None, {}, [], "text", {"hook_event_name": "Stop"}):
            self.assertEqual(self.hook(event), "")

    def test_checkpoint_only_and_unreadable_journal(self):
        path = self.root / "a db"
        store = Checkpoints(self.top, db=path)
        store.save("delivery", goal="Handle invoice webhooks", progress="Private", next_step="Check")
        self.hook(dict(self.start, source="clear"), db=path)
        hint = self.hint(self.hook(self.send, db=path))
        cmd = shlex.split(hint.splitlines()[-1])
        self.assertEqual(cmd[:5], ["brain", "--db", str(path), "recall", "--open"])
        self.assertRegex(cmd[5], r"^t\.[0-9a-f]{24}$")
        self.assertNotIn("delivery", hint)
        with chdir(self.top), redirect_stdout(io.StringIO()) as out:
            main(cmd[1:])
        self.assertEqual(json.loads(out.getvalue())["task"], "delivery")
        self.assertFalse(path.exists())
        self.hook(self.start)
        with patch.object(Checkpoints, "latest", side_effect=sqlite3.OperationalError("busy")):
            self.assertEqual(self.hook(self.send), "")

    def test_explicit_handoff_offers_one_opaque_reference(self):
        store = Checkpoints(self.top, db=self.brain.path)
        store.save("delivery-retries", goal="invoice webhooks", progress="Private",
                   next_step="Verify replay", source="pi:old")
        self.hook(self.start)
        request = dict(self.send, prompt="Continue task delivery-retries")
        hint = self.hint(self.hook(request))
        self.assertNotIn("delivery-retries", hint)
        cmd = shlex.split(hint.splitlines()[-1])
        with chdir(self.top), redirect_stdout(io.StringIO()) as out:
            main(cmd[1:])
        self.assertEqual(json.loads(out.getvalue())["task"], "delivery-retries")
        self.assertEqual(self.hook(request), "")

    def test_unsafe_identifier_never_enters_context(self):
        self.db.execute("UPDATE sessions SET session_id = 'odd name $(x)'")
        self.db.execute("UPDATE messages SET session_id = 'odd name $(x)'")
        self.assertIsNotNone(brain.recall(self.send["prompt"], path=self.top, db=self.brain.path))
        self.hook(self.start)
        self.assertEqual(self.hook(self.send), "")

    def test_suppress_pointer_when_lookup_itself_would_exceed_the_budget(self):
        record = Checkpoints(self.top, db=self.brain.path)
        record.save("task", goal="invoice webhooks", progress="🐕" * 390, next_step="Check")
        self.assertIsNotNone(brain.recall(self.send["prompt"], path=self.top, db=self.brain.path))
        self.hook(self.start)
        self.assertEqual(self.hook(self.send), "")

    @settings(max_examples=50, deadline=None)
    @given(st.lists(st.sampled_from(["startup", "clear", "resume", "compact", "submit", "other"]),
                    min_size=1, max_size=25))
    def test_gate_refines_two_state_model(self, events):
        gate = lambda event: hooks._first_prompt(event, self.brain.path)
        gate(dict(self.start, source="resume"))
        pending = False
        for event in events:
            if event == "submit":
                self.assertEqual(gate(self.send), pending)
                pending = False
            elif event == "other":
                self.assertFalse(gate(dict(self.send, hook_event_name="Stop")))
            else:
                self.assertFalse(gate(dict(self.start, source=event)))
                pending = event in ("startup", "clear")

    def test_concurrent_submissions_across_processes(self):
        self.hook(self.start)

        def submit(_):
            result = subprocess.run([sys.executable, "-m", "brain", "--db", self.brain.path,
                                     "brief", "--hook"], text=True, capture_output=True, check=True,
                                    input=json.dumps(self.send), timeout=10)
            self.assertEqual(result.stderr, "")
            return result.stdout

        with ThreadPoolExecutor(max_workers=6) as pool:
            replies = [r for r in pool.map(submit, range(6)) if r]
        self.assertEqual(len(replies), 1)
        self.assertIn("recall --open", self.hint(replies[0]))

    def test_installed_pi_extension_against_real_cli(self):
        if not shutil.which("node"):
            self.skipTest("Node 22.6+ required to execute the Pi extension")
        version = subprocess.check_output(["node", "-p", "process.versions.node"], text=True)
        if tuple(map(int, version.strip().split(".")[:2])) < (22, 6):
            self.skipTest("Node 22.6+ required to execute the Pi extension")
        # Use the same interpreter and import path as the test runner, including Nix's build tree.
        binary = self.root / "brain"
        binary.write_text(f"#!{sys.executable}\nfrom brain.cli import main\nmain()\n")
        binary.chmod(0o700)
        extension = self.root / "brain-brief.ts"
        extension.write_text(install.extension_text(str(binary), self.brain.path))
        env = dict(os.environ, BRAIN_BIN="", BRAIN_DB=str(self.root / "wrong"),
                   PI_CODING_AGENT="true")
        result = subprocess.run(["node", "--experimental-strip-types", Path(__file__).with_name("pi-hook.mjs"),
                                 extension, self.top], env=env, text=True, capture_output=True, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr)
