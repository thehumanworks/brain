"""End-to-end handoff. Run directly with a path to an installed brain command."""

import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class HandoffTest(unittest.TestCase):
    binary: str | None = None

    def test_agent_processes_in_linked_worktrees(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        home = Path(temp.name).resolve()
        repo, peer = home / "checkout", home / "linked checkout"
        repo.mkdir()
        index = home / "private data" / "index.db"
        env = {"PATH": os.environ["PATH"], "HOME": str(home), "BRAIN_DB": str(index)}
        if self.binary:
            program = [self.binary]
        else:
            # Agent commands must work without any terminal or test dependencies.
            env["PYTHONPATH"] = str(Path(__file__).resolve().parents[1] / "src")
            program = [sys.executable, "-S", "-m", "brain"]

        def git(*args):
            subprocess.run(["git", *args], cwd=repo, env=env, capture_output=True, check=True, timeout=10)

        git("init", "-q")
        (repo / "queue.py").write_text("retry = True\n")
        git("add", "queue.py")
        git("-c", "user.name=Test", "-c", "user.email=test@example.org", "commit", "-qm", "base")
        git("worktree", "add", "-q", "--detach", str(peer))

        def run(*args, cwd=peer, event=None, conflict=False, **session):
            result = subprocess.run([*program, *args], cwd=cwd, env=env | session,
                                    input=json.dumps(event) if event else "", capture_output=True,
                                    text=True, timeout=10)
            self.assertEqual(result.returncode, int(conflict), result.stderr)
            if conflict:
                self.assertIn("expected 1", result.stderr)
            else:
                self.assertEqual(result.stderr, "")
            return result.stdout

        run("checkpoint", "delivery", "--goal", "Prevent duplicate invoice webhooks",
            "--progress", "Stored delivery IDs", "--next", "Verify replay", "--file", "queue.py",
            cwd=repo, CODEX_THREAD_ID="writer")
        self.assertFalse(index.exists())

        def hook(event, **fields):
            data = dict(hook_event_name=event, session_id="reader", cwd=str(peer), **fields)
            return run("brief", "--hook", event=data, CLAUDE_CODE_SESSION_ID="reader")

        self.assertEqual(hook("SessionStart", source="startup"), "")
        hint = hook("UserPromptSubmit", prompt="Fix duplicate invoice webhooks")
        self.assertTrue(hint)
        self.assertLessEqual(len(hint.encode()), 512)
        self.assertNotIn("Stored", hint)
        self.assertEqual(hook("UserPromptSubmit", prompt="invoice webhooks"), "")
        cmd = shlex.split(json.loads(hint)["hookSpecificOutput"]["additionalContext"].splitlines()[-1])
        self.assertEqual(cmd[:3], ["brain", "recall", "--open"])
        opened = run(*cmd[1:], CLAUDE_CODE_SESSION_ID="reader")
        self.assertLessEqual(len(opened.encode()), 1024)
        self.assertEqual(json.loads(opened)["task"], "delivery")
        self.assertEqual(run(*cmd[1:], cwd=home), "null\n")
        before = json.loads(run("resume", "delivery", "--json"))
        self.assertEqual(before["source"], "codex:writer")
        self.assertIs(before["head_changed"], False)
        self.assertEqual(before["changed_files"], [])

        (peer / "queue.py").write_text("retry = False\n")
        self.assertEqual(run(*cmd[1:]), "null\n")
        self.assertEqual(json.loads(run("resume", "delivery", "--json"))["changed_files"], ["queue.py"])
        run("checkpoint", "delivery", "--expect", "1", "--progress", "Updated retry policy",
            "--next", "Test restart", PI_SESSION_ID="reviewer")
        run("checkpoint", "delivery", "--expect", "1", "--progress", "Older view",
            "--next", "Retry", cwd=repo, conflict=True, CODEX_THREAD_ID="writer")
        current = json.loads(run("resume", "delivery", "--json"))
        self.assertEqual((current["source"], current["revision"]), ("pi:reviewer", 2))
        run("checkpoint", "delivery", "--expect", "2", "--status", "done",
            "--progress", "Restart verified", "--evidence", "Replay passed",
            CLAUDE_CODE_SESSION_ID="reader")
        self.assertEqual(run(*cmd[1:]), "null\n")
        self.assertEqual(json.loads(run("resume", "--json")), [])
        self.assertFalse(index.exists())


if __name__ == "__main__":
    if len(sys.argv) == 2 and not sys.argv[1].startswith("-"):
        HandoffTest.binary = str(Path(sys.argv.pop()).resolve())
    unittest.main()
