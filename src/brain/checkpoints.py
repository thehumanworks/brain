"""Revisioned task handovers. A transcript index can be rebuilt. This journal cannot."""

import hashlib
import json
import os
import re
import sqlite3
import subprocess
import time
from collections.abc import Iterable
from contextlib import closing
from dataclasses import dataclass
from pathlib import Path

from brain.brief import SESSION_ENV
from brain.db import default_path
from brain.errors import BrainError
from brain.project import checkout

SCHEMA = """
CREATE TABLE IF NOT EXISTS revisions (
    project TEXT NOT NULL,
    task TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    status TEXT NOT NULL CHECK (status IN ('active', 'blocked', 'done')),
    goal TEXT NOT NULL,
    progress TEXT NOT NULL,
    next_step TEXT,
    evidence TEXT,
    source TEXT,
    recorded_at INTEGER NOT NULL,
    head TEXT,
    files TEXT NOT NULL,
    PRIMARY KEY (project, task, revision),
    CHECK ((status = 'done' AND next_step IS NULL AND evidence IS NOT NULL)
        OR (status != 'done' AND next_step IS NOT NULL))
) WITHOUT ROWID
"""
FILE_LIMIT = 4 * 1024 * 1024


class CheckpointConflict(BrainError):
    """Another writer advanced the task or the task is already complete."""


@dataclass(frozen=True, slots=True)
class Checkpoint:
    task: str
    revision: int
    status: str
    goal: str
    progress: str
    next_step: str | None
    evidence: str | None
    source: str | None
    recorded_at: int
    head: str | None
    files: tuple[str, ...]
    changed_files: tuple[str, ...] | None = None  # checked on resume
    head_changed: bool | None = None


def _field(name: str, value: str, limit: int) -> str:
    value = " ".join(value.split())
    if not value or not value.isprintable() or len(value) > limit:
        raise BrainError(f"{name} must be 1–{limit} printable characters")
    return value


def _source() -> str | None:
    names = [f"{agent}:{os.environ[key]}" for agent, key in SESSION_ENV.items()
             if os.environ.get(key)]
    return names[0] if len(names) == 1 else None


def _head(top: Path) -> str | None:
    if (top / ".git").exists():
        try:
            return subprocess.check_output(
                ["git", "-C", str(top), "rev-parse", "--verify", "HEAD"],
                text=True, stderr=subprocess.DEVNULL, timeout=1,
            ).strip()
        except (OSError, subprocess.SubprocessError):
            pass
    return None


def _fingerprint(top: Path, name: str) -> str | None:
    """Record presence and contents, never the file itself. Missing is a valid baseline."""
    file = top / name
    if not file.is_relative_to(top) or file.resolve() != file or ".git" in file.relative_to(top).parts:
        raise BrainError(f"file must stay inside this checkout without symlinks: {name!r}")
    for parent in file.parents:
        if parent == top:
            break
        if (parent / ".git").exists():
            raise BrainError(f"file belongs to another checkout: {name!r}")
    try:
        file.stat()
    except FileNotFoundError:
        return None
    if not file.is_file():
        raise BrainError(f"expected a regular file: {name!r}")
    with file.open("rb") as stream:
        data = stream.read(FILE_LIMIT + 1)
    if len(data) > FILE_LIMIT:
        raise BrainError(f"file exceeds 4 MiB: {name!r}")
    return hashlib.blake2b(data, digest_size=16).hexdigest()


def _record(row: sqlite3.Row, verify: Path | None = None) -> Checkpoint:
    values = dict(row)
    del values["project"]
    files = json.loads(values.pop("files"))
    if verify is not None:
        changed = []
        for name, old in files.items():
            try:
                if _fingerprint(verify, name) == old:
                    continue
            except (BrainError, OSError):
                pass
            changed.append(name)
        values["changed_files"] = tuple(changed)
        if values["head"]:
            values["head_changed"] = _head(verify) != values["head"]
    return Checkpoint(**values, files=tuple(files))


class Checkpoints:
    """One project's task journal, keyed by the same `db` path as Brain, independent of indexing."""

    def __init__(self, path: str | Path = ".", *, db: str | Path | None = None):
        self.directory = Path(path).expanduser().resolve()
        self.top, root = checkout(self.directory)
        self.project = str(root)
        index = Path(db) if db is not None else default_path()
        self.path = Path(str(index.resolve()) + ".tasks")

    def _connect(self, write=False) -> sqlite3.Connection:
        if write:
            self.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            try:
                self.path.touch(mode=0o600, exist_ok=False)
            except FileExistsError:
                pass
        uri = self.path.as_uri() + ("?mode=rw" if write else "?mode=ro")
        db = sqlite3.connect(uri, uri=True, timeout=2, isolation_level=None)
        db.row_factory = sqlite3.Row
        return db

    def latest(self, *, task: str | None = None) -> list[Checkpoint]:
        """Latest snapshots, optionally for one exact task. Does no file comparisons."""
        if not self.path.exists():
            return []
        with closing(self._connect()) as db:
            if task is not None:
                return [_record(row) for row in db.execute(
                    "SELECT * FROM revisions WHERE project = ? AND task = ? ORDER BY revision DESC LIMIT 1",
                    (self.project, task))]
            return [_record(row) for row in db.execute(
                """SELECT * FROM revisions WHERE project = :project AND (task, revision) IN
                       (SELECT task, max(revision) FROM revisions WHERE project = :project GROUP BY task)
                   ORDER BY recorded_at DESC, task""", {"project": self.project})]

    def resume(self, task: str, *, revision: int | None = None) -> Checkpoint:
        """Read one revision and compare its evidence with the caller's checkout."""
        if revision is not None and not 1 <= revision < 1 << 63:
            raise BrainError("revision must be a positive SQLite integer")
        if self.path.exists():
            with closing(self._connect()) as db:
                row = db.execute(
                    "SELECT * FROM revisions WHERE project = ? AND task = ? "
                    "AND (? IS NULL OR revision = ?) ORDER BY revision DESC LIMIT 1",
                    (self.project, task, revision, revision),
                ).fetchone()
                if row:
                    return _record(row, self.top)
        raise BrainError(f"no matching checkpoint for {task!r} in this project")

    def save(self, task: str, *, progress: str, goal: str | None = None,
             next_step: str | None = None, evidence: str | None = None,
             status: str = "active", expect: int = 0, source: str | None = None,
             files: Iterable[str | Path] | None = None) -> Checkpoint:
        """Create at revision zero or replace the current snapshot with a checked append."""
        if not self.directory.is_dir():
            raise BrainError("checkpoint directory does not exist")
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}", task):
            raise BrainError("use a short task id such as invoice-retry (up to 64 characters)")
        if status not in ("active", "blocked", "done") or expect < 0:
            raise BrainError("invalid status or expected revision")
        if not expect and goal is None:
            raise BrainError("create with --goal or update with --expect <revision>")
        if status == "done":
            if next_step is not None or evidence is None:
                raise BrainError("done requires --evidence and no --next")
        elif next_step is None:
            raise BrainError("active and blocked tasks require --next")
        progress = _field("progress", progress, 400)
        goal = _field("goal", goal, 200) if goal is not None else None
        next_step = _field("next step", next_step, 240) if next_step is not None else None
        evidence = _field("evidence", evidence, 300) if evidence is not None else None
        source = source if source is not None else _source()
        if source is not None and not re.fullmatch(r"[\w.-]{1,32}:[\w.-]{1,128}", source):
            raise BrainError("source must be agent:session")
        with closing(self._connect(write=True)) as db, db:
            db.execute(SCHEMA)
            db.execute("BEGIN IMMEDIATE")
            previous = db.execute(
                "SELECT * FROM revisions WHERE project = ? AND task = ? ORDER BY revision DESC LIMIT 1",
                (self.project, task),
            ).fetchone()
            current = previous["revision"] if previous else 0
            if current != expect:
                raise CheckpointConflict(f"{task} is at revision {current}, expected {expect}. "
                                         f"Read `brain resume {task}` before retrying.")
            if previous and previous["status"] == "done":
                raise CheckpointConflict(f"{task} is complete. Use a new task id.")
            if previous:
                if goal is not None and goal != previous["goal"]:
                    raise BrainError("goal changed. Use a new task id for a different goal.")
                goal = previous["goal"]
            names = json.loads(previous["files"]) if previous else {}
            if files is not None:
                names = {}
                for file in files:
                    path = (self.directory / file).absolute()
                    if (not path.is_relative_to(self.top) or not str(path).isprintable()
                            or len(str(path.relative_to(self.top))) > 240):
                        raise BrainError(f"invalid checkpoint file: {file!r}")
                    names[str(path.relative_to(self.top))] = None
            if len(names) > 8:
                raise BrainError("track at most eight files per checkpoint")
            hashes = {name: _fingerprint(self.top, name) for name in names}
            row = db.execute(
                "INSERT INTO revisions VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING *",
                (self.project, task, current + 1, status, goal, progress, next_step, evidence,
                 source, time.time_ns() // 1_000_000, _head(self.top), json.dumps(hashes)),
            ).fetchone()
            return _record(row)
