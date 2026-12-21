import io
import json
import os
import subprocess
from contextlib import chdir, redirect_stdout
from unittest.mock import patch

from brain import handovers, project_root
from brain.cli import main
from test_brain import Fixture, claude, jsonl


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
