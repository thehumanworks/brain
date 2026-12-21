import io
import json
import os
import tempfile
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import chdir, redirect_stdout
from itertools import product
from pathlib import Path
from unittest.mock import patch

from hypothesis import given, settings, strategies as st

import checkpoint_spec
from brain import Brain, BrainError, CheckpointConflict, Checkpoints
from brain.cli import main
from test_brain import AGENT_ENV
from test_project import git


class CheckpointTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.repo = self.root / "project"
        self.repo.mkdir()
        self.index = self.root / "data/index.db"
        self.store = Checkpoints(self.repo, db=self.index)
        env = patch.dict(os.environ, {name: "" for name in AGENT_ENV})
        env.start()
        self.addCleanup(env.stop)

    def cli(self, *args):
        with redirect_stdout(io.StringIO()) as out:
            main(["--db", str(self.index), *args, "--path", str(self.repo), "--json"])
        return json.loads(out.getvalue())

    @unittest.skipUnless(os.name == "posix", "POSIX permission bits")
    def test_new_databases_and_sqlite_sidecars_start_private(self):
        index = self.index.with_name("notes ?#.db")
        store = Checkpoints(self.repo, db=index)
        old = os.umask(0)
        try:
            with Brain(index) as writer:
                store.save("invoice", goal="Invoices", progress="Started", next_step="Test")
                self.assertEqual(writer.db.execute("PRAGMA journal_mode").fetchone()[0], "wal")
                # SQLite can defer creating these files until the first WAL write.
                writer.db.execute("INSERT INTO checkpoints VALUES ('test', 'test', 0, 0, 0, 0, '')")
                self.assertEqual(index.parent.stat().st_mode & 0o777, 0o700)
                for path in (index, Path(f"{index}-wal"), Path(f"{index}-shm"), store.path):
                    self.assertEqual(path.stat().st_mode & 0o777, 0o600, path)
                with Brain(index, readonly=True) as reader:
                    self.assertEqual(reader.sessions(), [])
        finally:
            os.umask(old)

    @unittest.skipUnless(os.name == "posix", "POSIX permission bits")
    def test_existing_permissions_are_the_owners_choice(self):
        self.index.parent.mkdir()
        self.index.parent.chmod(0o750)
        self.index.touch()
        self.index.chmod(0o640)
        with Brain(self.index):
            self.assertEqual(self.index.parent.stat().st_mode & 0o777, 0o750)
            self.assertEqual(self.index.stat().st_mode & 0o777, 0o640)

    def test_memory_index_creates_no_file(self):
        with chdir(self.repo), Brain(":memory:") as memory:
            self.assertEqual(memory.db.execute("PRAGMA database_list").fetchone()[2], "")
            self.assertEqual(list(self.repo.iterdir()), [])

    def test_cross_harness_handover_without_transcripts(self):
        self.assertEqual(self.cli("resume"), [])
        with self.assertRaisesRegex(SystemExit, "no matching checkpoint"):
            self.cli("resume", "retry")
        self.assertFalse(self.index.parent.exists())
        with patch.dict(os.environ, {"CODEX_THREAD_ID": "first"}):
            first = self.cli("checkpoint", "retry", "--goal", "Deduplicate invoices",
                             "--progress", "Persisted delivery id", "--next", "Test replay")
        self.assertEqual(first["source"], "codex:first")
        self.assertEqual(first["revision"], 1)
        self.assertEqual(self.store.path.stat().st_mode & 0o077, 0)
        self.assertFalse(self.index.exists())
        self.assertEqual(list(self.repo.iterdir()), [])
        self.assertEqual(self.cli("resume", "retry")["next_step"], "Test replay")
        with patch.dict(os.environ, {"CLAUDE_CODE_SESSION_ID": "second"}):
            second = self.cli("checkpoint", "retry", "--expect", "1", "--progress", "Test failed",
                              "--next", "Await a sandbox account", "--status", "blocked")
        self.assertEqual(second["source"], "claude:second")
        self.assertEqual(self.cli("resume"), [dict(task="retry", revision=2, status="blocked",
                                                   goal="Deduplicate invoices")])
        with self.assertRaisesRegex(SystemExit, "revision 2"):
            self.cli("checkpoint", "retry", "--expect", "1", "--progress", "stale", "--next", "lost")
        with patch.dict(os.environ, {"PI_SESSION_ID": "third"}):
            self.cli("checkpoint", "retry", "--expect", "2", "--status", "done",
                     "--progress", "Handled replay", "--evidence", "test_replay passed")
        self.assertEqual(self.cli("resume"), [])
        self.assertEqual(self.cli("resume", "retry")["source"], "pi:third")
        self.assertEqual(self.cli("resume", "retry", "--revision", "1")["source"], "codex:first")
        with Brain(self.index) as index:
            self.assertEqual(index.stats().size, self.index.stat().st_size +
                             Path(f"{self.index}-wal").stat().st_size)
        self.index.unlink()
        self.assertEqual(self.cli("resume", "retry")["revision"], 3)

    def test_git_and_file_evidence_are_compared_in_the_receiving_worktree(self):
        git(self.repo, "init", "-q")
        path = self.repo / "src"
        path.mkdir()
        (path / "a").write_text("local bytes never copied")
        git(self.repo, "add", "src/a")
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "base")
        linked = self.root / "sibling worktree"
        git(self.repo, "worktree", "add", "--detach", linked)
        saved = Checkpoints(path, db=self.index).save("fix", goal="goal", progress="first",
                                                     next_step="verify", files=["a", "b"])
        self.assertEqual(saved.files, ("src/a", "src/b"))
        self.assertNotIn(b"local bytes", self.store.path.read_bytes())
        receiving = Checkpoints(linked, db=self.index)
        clean = receiving.resume("fix")
        self.assertEqual(clean.changed_files, ())
        self.assertFalse(clean.head_changed)
        (linked / "src/a").write_text("uncommitted")
        (linked / "src/b").touch()
        changed = receiving.resume("fix")
        self.assertEqual(changed.changed_files, ("src/a", "src/b"))
        self.assertFalse(changed.head_changed)
        git(linked, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qam", "change")
        self.assertTrue(receiving.resume("fix").head_changed)
        self.assertEqual(self.store.resume("fix").changed_files, ())
        receiving.save("fix", progress="second", next_step="check", expect=1)
        self.assertEqual(self.store.resume("fix").changed_files, ("src/a", "src/b"))
        self.assertEqual(receiving.resume("fix", revision=1).changed_files, ("src/a", "src/b"))

    def test_invalid_edits_leave_history_intact(self):
        self.store.save("x", goal="one", progress="ok", next_step="go")
        (self.repo / "link").symlink_to(self.index.parent)
        (self.repo / "nested/.git").mkdir(parents=True)
        (self.repo / "large").write_bytes(b"x" * (4 * 1024 * 1024 + 1))
        previous = self.store.latest()
        defaults = dict(progress="ok", next_step="go", expect=1)
        for edit in (dict(goal="two"), dict(next_step=" "), dict(status="unknown"),
                     dict(progress="\x1b"), dict(source="injected"), dict(progress="x" * 401),
                     dict(files=["../other"]), dict(files=["link/file"]), dict(files=["large"]),
                     dict(files=["nested/file"]), dict(files=["x" * 256]),
                     dict(files=[str(n) for n in range(9)]), dict(files=[".git/config"])):
            with self.assertRaises(BrainError):
                self.store.save("x", **(defaults | edit))
            self.assertEqual(self.store.latest(), previous)
        with self.assertRaises(BrainError):
            self.store.save("../name", **defaults)
        another = self.root / "elsewhere/project"
        another.mkdir(parents=True)
        other = Checkpoints(another, db=self.index)
        self.assertEqual(other.latest(), [])
        other.save("x", goal="another", progress="new", next_step="go")
        self.assertEqual(other.resume("x").goal, "another")
        self.assertEqual(self.store.latest(), previous)

    def test_one_winner_per_revision(self):
        barrier = threading.Barrier(6)

        def attempt(i):
            barrier.wait(timeout=10)
            try:
                self.store.save("task", goal="g", progress=f"agent {i}", next_step="go", expect=rev)
                return i
            except CheckpointConflict:
                return None

        with ThreadPoolExecutor(max_workers=6) as pool:
            for rev in (0, 1):
                winners = [i for i in pool.map(attempt, range(6)) if i is not None]
                self.assertEqual(len(winners), 1)
                saved = self.store.resume("task")
                self.assertEqual((saved.revision, saved.progress), (rev+1, f"agent {winners[0]}"))

    def test_symbolic_handover_invariants(self):
        self.assertEqual(len(list(checkpoint_spec.check())), 10)

    def test_transition_table(self):
        """Exhaust the 96 abstract edges. A rejected transition is a stutter."""
        states = ("active", "blocked", "done")
        cases = product((None, *states), states, (False, True), (False, True), (False, True))
        for i, (old, new, matches, step, evidence) in enumerate(cases):
            task = f"task{i}"
            if old:
                self.store.save(task, goal="g", progress="first", status=old, evidence="check",
                                next_step=None if old == "done" else "go")
            revision = int(bool(old))
            values = dict(goal="g", progress="second", status=new,
                          expect=revision if matches else revision+1,
                          next_step="go" if step else None, evidence="check" if evidence else None)
            valid = checkpoint_spec.permits(old, new, values["expect"], step, evidence)
            if valid:
                saved = self.store.save(task, **values)
                self.assertEqual((saved.status, saved.revision), (new, revision+1))
            else:
                with self.assertRaises(BrainError):
                    self.store.save(task, **values)
                if old:
                    self.assertEqual(self.store.resume(task).revision, revision)
                else:
                    with self.assertRaises(BrainError):
                        self.store.resume(task)
            if old:
                self.assertEqual(self.store.resume(task, revision=1).progress, "first")

    @settings(max_examples=25, deadline=None)
    @given(st.lists(st.tuples(st.sampled_from(["a", "b"]), st.booleans(),
                              st.sampled_from(["active", "blocked", "done"])), min_size=1, max_size=15))
    def test_interleaved_history_matches_an_append_only_model(self, actions):
        with tempfile.TemporaryDirectory(dir=self.root) as folder:
            store = Checkpoints(folder, db=self.index)
            history = {"a": [], "b": []}
            for i, (task, fresh, status) in enumerate(actions):
                log = history[task]
                values = dict(goal=task, progress=str(i), status=status, evidence="ok",
                              next_step=None if status == "done" else "next",
                              expect=len(log) if fresh else len(log)+1)
                if fresh and (not log or log[-1][0] != "done"):
                    store.save(task, **values)
                    log.append((status, str(i)))
                else:
                    with self.assertRaises(CheckpointConflict):
                        store.save(task, **values)
                self.assertEqual({c.task: (c.status, c.progress) for c in store.latest()},
                                 {k: v[-1] for k, v in history.items() if v})
            for name, log in history.items():
                for r, pair in enumerate(log, 1):
                    row = store.resume(name, revision=r)
                    self.assertEqual((row.status, row.progress), pair)
