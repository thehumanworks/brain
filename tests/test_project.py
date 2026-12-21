import io
import json
import os
import subprocess
from contextlib import chdir, redirect_stderr, redirect_stdout
from functools import reduce
from itertools import product
from unittest.mock import patch

from brain import Checkpoints, Commit, handovers, indexer, open_reference, project_root, recall
from brain.brief import in_repo
from brain.cli import main
from brain.project import common_cwd
from test_brain import Fixture, claude, codex, jsonl


def git(repo, *args):
    subprocess.run(["git", "-C", repo, *args], check=True, capture_output=True)


class ProjectTest(Fixture):
    def setUp(self):
        super().setUp()
        self.root = self.root.resolve()
        self.repo = self.root / "service_%"
        self.repo.mkdir()
        git(self.repo, "init", "-q")

    def session(self, sid, cwd):
        self.write(f"claude/projects/x/{sid}.jsonl", jsonl(
            claude("u", "user", f"marker prompt {sid}", cwd=str(cwd)),
            claude("a", "assistant", f"outcome {sid}", cwd=str(cwd))))

    def check_scope(self, directory, expected):
        self.assertCountEqual([s.session_id for s in self.brain.sessions(within=directory)], expected)
        self.assertCountEqual([h.session_id for h in self.hits("marker", within=directory)], expected)
        self.assertCountEqual([b.session.session_id for b in self.brain.recent_work(directory, limit=20)],
                              expected)

    def test_codex_can_change_project_inside_a_session(self):
        other = self.root / "other"
        other.mkdir()
        git(other, "init", "-q")
        first = jsonl({"type": "session_meta", "payload": {"cwd": str(self.repo)}},
                      codex("message", role="user", content="marker initial request"),
                      codex("message", role="assistant", content="The first project was fixed."))
        second = jsonl({"type": "turn_context", "payload": {"cwd": str(other)}},
                       codex("message", role="user", content="invoice webhooks"),
                       codex("message", role="assistant", content="The second project uses a ledger."))
        back = jsonl({"type": "turn_context", "payload": {"cwd": str(self.repo)}})
        for i, chunks in enumerate(([first + second + back], [first, second, back], [first + second])):
            path = f"codex/sessions/2026/10/28/rollout-2026-10-28T10-00-00-mixed{i}.jsonl"
            with patch.object(indexer, "BATCH", 1 if i == 2 else 2000):
                for chunk in chunks:
                    self.write(path, chunk, append=True)
                    self.brain.index()
            self.assertIsNone(self.brain.session(f"mixed{i}").cwd)
            for repo in (self.repo, other):
                self.check_scope(repo, [])
                self.assertIsNone(recall("invoice webhooks", path=repo, db=self.brain.path))
        self.assertEqual(len(self.hits("invoice webhooks")), 3)
        self.assertTrue(all(h.cwd is None for h in self.hits("invoice webhooks")))

    def test_changing_to_a_subdirectory_or_linked_worktree_keeps_the_session(self):
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q",
            "--allow-empty", "-m", "base")
        other = self.root / "linked"
        git(self.repo, "worktree", "add", "--detach", other)
        subdir = self.repo / "src"
        subdir.mkdir()
        self.write("claude/projects/x/inside.jsonl", jsonl(
            claude("1", "user", "marker invoice webhooks", cwd=str(self.repo)),
            claude("2", "assistant", "Prepare a test.", cwd=str(subdir)),
            claude("3", "assistant", "Deduplicate with delivery ID.", cwd=str(other))))
        self.brain.index()
        self.check_scope(other, ["inside"])
        self.assertEqual(recall("invoice webhooks", path=subdir, db=self.brain.path).session_id, "inside")

    def test_recheck_recovers_earlier_location_evidence_without_losing_history(self):
        top = self.root / "second"
        top.mkdir()
        mixed = jsonl(claude("u", "user", "marker invoice webhooks", cwd=str(self.repo)),
                      claude("a", "assistant", "Keep this reply.", cwd=str(top)))
        self.write("claude/projects/x/mixed.jsonl", mixed)
        gone = self.write("claude/projects/x/deleted.jsonl",
                          jsonl(claude("z", "user", "Retain history", cwd=str(top))))
        self.brain.index()
        gone.unlink()
        # An already stamped file from a writer that recorded only the first directory.
        self.db.execute("UPDATE sessions SET cwd = ? WHERE session_id = 'mixed'", (str(self.repo),))
        sql = "SELECT id, text FROM messages ORDER BY id"
        before = self.db.execute(sql).fetchall()
        self.brain.index()
        self.assertTrue(self.hits("invoice", within=self.repo))
        with redirect_stderr(io.StringIO()):
            main(["--db", str(self.brain.path), "index", "--recheck"])
        self.assertFalse(self.hits("invoice", within=self.repo))
        self.assertEqual(before, self.db.execute(sql).fetchall())
        self.assertEqual(self.brain.index(recheck=True).messages, 0)

    def test_directory_evidence_is_independent_of_batch_boundaries(self):
        subdir = self.repo / "src"
        subdir.mkdir()
        other = self.repo / "nested"
        (other / ".git").mkdir(parents=True)
        paths = [None, "", str(self.repo), str(subdir), str(other), str(self.repo / "missing")]
        for a, b, c in product(paths, repeat=3):
            self.assertEqual(reduce(common_cwd, (a, b, c)), common_cwd(a, common_cwd(b, c)))
        self.assertEqual(common_cwd(str(self.repo), str(other)), "")
        self.assertEqual(common_cwd(str(self.repo), str(self.repo / "missing")), "")

    def test_first_commit_requires_a_new_checkpoint(self):
        store = Checkpoints(self.repo, db=self.brain.path)
        store.save("delivery", goal="invoice webhooks", progress="Drafted", next_step="Test")
        options = dict(path=self.repo, db=self.brain.path)
        ref = recall("invoice webhooks", **options).ref
        self.assertIsNone(store.resume("delivery").head_changed)
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q",
            "--allow-empty", "-m", "initial")
        self.assertTrue(store.resume("delivery").head_changed)
        self.assertIsNone(open_reference(ref, **options))
        self.assertIsNone(recall("invoice webhooks", **options))
        store.save("delivery", expect=1, progress="Rechecked", next_step="Test")
        self.assertEqual(recall("invoice webhooks", **options).revision, 2)

    def test_an_inherited_git_directory_cannot_mask_a_commit_or_supply_a_brief(self):
        other = self.root / "unrelated"
        other.mkdir()
        commit = ("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m")
        store = Checkpoints(self.repo, db=self.brain.path)
        git(other, "init", "-q")
        for directory in (self.repo, other):
            git(directory, *commit, directory.name)

        def head(directory):
            return subprocess.check_output(["git", "-C", directory, "rev-parse", "HEAD"], text=True).strip()

        local, foreign = head(self.repo), head(other)
        env = {"GIT_DIR": str(other / ".git"), "GIT_COMMON_DIR": str(other / ".git"),
               "GIT_WORK_TREE": str(other), "GIT_OBJECT_DIRECTORY": str(other / ".git/objects")}
        with patch.dict(os.environ, env):
            saved = store.save("delivery", goal="invoice webhooks", progress="Drafted", next_step="Test")
            self.assertEqual(saved.head, local)
            commits = [Commit(local, "", "local"), Commit(foreign, "", "elsewhere")]
            self.assertEqual(in_repo(commits, self.repo), commits[:1])
            self.assertFalse(store.resume("delivery").head_changed)
        git(self.repo, *commit, "new commit")
        with patch.dict(os.environ, env):
            self.assertTrue(store.resume("delivery").head_changed)
            self.assertIsNone(recall("invoice webhooks", path=self.repo, db=self.brain.path))

    def test_uninitialized_nested_boundary_cannot_inherit_its_parent_commit(self):
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q",
            "--allow-empty", "-m", "parent")
        nested = self.repo / "subproject"
        (nested / ".git").mkdir(parents=True)
        task = Checkpoints(nested, db=self.brain.path)
        self.assertIsNone(task.save("init", goal="Set up", progress="Started", next_step="Commit").head)

    def test_boundaries_across_all_three_readers(self):
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q",
            "--allow-empty", "-m", "base")
        sibling = self.root / "other tree"
        git(self.repo, "worktree", "add", "--detach", sibling)
        nested = self.repo / "vendor"
        nested.mkdir()
        git(nested, "init", "-q")
        outside = self.root / "different" / self.repo.name
        outside.mkdir(parents=True)
        (self.repo / "link").symlink_to(outside)
        (sibling / "src").mkdir()
        (self.repo / "lib").mkdir()
        (self.root / "serviceX").mkdir()
        for sid, cwd in (("a", self.repo), ("b", self.repo / "lib"), ("c", sibling / "src"),
                         ("d", nested), ("e", outside), ("f", self.repo / "link"),
                         ("g", self.root / "deleted" / self.repo.name), ("h", self.root / "serviceX"),
                         ("i", self.repo / "missing"), ("j", self.root)):
            self.session(sid, cwd)
        self.brain.index()
        self.assertEqual(project_root(sibling / "src"), self.repo)
        for directory in (self.repo, self.repo / "lib", sibling, sibling / "src"):
            self.check_scope(directory, ["a", "b", "c"])
        self.check_scope(nested, ["d"])
        self.check_scope(self.root, ["j"])  # outside Git, only this exact directory
        self.check_scope(self.root / "absent", [])
        with patch.dict(os.environ, {"HOME": str(self.repo)}):
            self.check_scope(self.repo, ["a"])  # dotfiles repositories

        for rows in (self.hits("marker", project="service_%"),
                     self.brain.sessions(project="service_%")):
            self.assertIn("g", [r.session_id for r in rows])
            self.assertNotIn("h", [r.session_id for r in rows])
        with self.assertRaises(ValueError):
            self.brain.search("marker", within=self.repo, project="%")

        for args in (["search", "marker"], ["list"]):
            out = io.StringIO()
            with chdir(sibling), redirect_stdout(out):
                main(["--db", str(self.brain.path), *args, "--here", "--json"])
            self.assertCountEqual([r["session_id"] for r in json.loads(out.getvalue())], ["a", "b", "c"])

    def test_stale_worktree_links_cannot_borrow_another_projects_identity(self):
        gitdir = self.repo / ".git/worktrees/stale"
        gitdir.mkdir(parents=True)
        (gitdir / "commondir").write_text("../..\n")
        other = self.root / "stale"
        other.mkdir()
        (other / ".git").write_text(f"gitdir: {gitdir}\n")
        (gitdir / "gitdir").write_text(str(self.repo / ".git"))
        self.assertEqual(project_root(other), other)
        self.session("main", self.repo)
        self.session("stale", other)
        self.brain.index()
        self.check_scope(other, ["stale"])
        self.check_scope(self.repo, ["main"])

    def test_handover_does_not_follow_links(self):
        other = self.root / "notes"
        other.mkdir()
        (other / "note.md").write_text("another project")
        directory = self.repo / ".agents/brain"
        directory.parent.mkdir()
        directory.symlink_to(other)
        self.assertEqual(handovers(self.repo), [])
        directory.unlink()
        directory.mkdir()
        (directory / "link.md").symlink_to(other / "note.md")
        self.assertEqual(handovers(self.repo), [])
