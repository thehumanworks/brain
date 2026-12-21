"""Exercise actual SQLite snapshots, failures and concurrent schema changes."""

import os
import sqlite3
import subprocess
import sys
import tempfile
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

from hypothesis import given, settings, strategies as st

from brain import Brain, Checkpoints, IndexFormatError, db, indexer
from brain.sources import SourceFile
from test_brain import Fixture, claude, jsonl, legacy_index


def history(conn):
    return [tuple(row) for row in conn.execute(
        "SELECT id, agent, session_id, source_id, ts, role, kind, text FROM messages ORDER BY id")]


class PreservationTest(unittest.TestCase):
    def test_newer_creator_wins_before_the_write_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "new"

            def create_before_lock(statement):
                if statement == "BEGIN IMMEDIATE":
                    with Brain(path) as newer:
                        newer.db.execute("PRAGMA user_version = 999")

            with closing(sqlite3.connect(path, isolation_level=None)) as waiting:
                waiting.set_trace_callback(create_before_lock)
                with self.assertRaisesRegex(IndexFormatError, "format 999"):
                    db._prepare(waiting, path)
                self.assertEqual(waiting.execute("PRAGMA user_version").fetchone()[0], 999)
            self.assertFalse(list(Path(tmp).glob("*.v*-*")))

    def test_parallel_first_starts_share_one_empty_index(self):
        with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(6) as pool:
            barrier = threading.Barrier(6)

            def create(_):
                barrier.wait(10)
                with Brain(Path(tmp) / "new") as writer:
                    return writer.db.execute("PRAGMA user_version").fetchone()[0]

            self.assertEqual(list(pool.map(create, range(6))), [db.VERSION] * 6)
            self.assertFalse(list(Path(tmp).glob("*.v*-*")))

    @settings(max_examples=20, deadline=None)
    @given(st.integers(1, 4), st.lists(st.text(max_size=100), min_size=1, max_size=15))
    def test_wal_and_journal_survive_every_supported_migration(self, version, messages):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            path = directory / "custom index #1.db"
            tasks = Checkpoints(directory, db=path)
            saved = tasks.save("a", goal="Verify continuity", progress="Started", next_step="Check")
            with Brain(path) as old:
                old.db.execute("PRAGMA wal_autocheckpoint = 0")
                old.db.execute("INSERT INTO sessions(agent, session_id, path, messages) "
                               "VALUES ('pi', 'p', '/gone', ?)", (len(messages),))
                old.db.executemany(
                    "INSERT INTO messages(agent, session_id, source_id, role, kind, text) "
                    "VALUES ('pi', 'p', ?, 'assistant', 'text', ?)",
                    [(str(i), "marker " + text) for i, text in enumerate(messages)])
                if version < 4:
                    legacy_index(old.db, version)
                else:
                    old.db.execute("PRAGMA user_version = 4")
                rows = history(old.db)
                self.assertGreater(Path(f"{path}-wal").stat().st_size, 0)
                with Brain(path, readonly=True) as reader:
                    self.assertEqual(history(reader.db), rows)
                self.assertFalse(list(directory.glob("*.v*-*")))
                with Brain(path) as upgraded:
                    self.assertEqual(history(upgraded.db), rows)
                    self.assertEqual(upgraded.db.execute("PRAGMA user_version").fetchone()[0], db.VERSION)
                    self.assertTrue(upgraded.search("marker"))
                with Brain(path):
                    pass  # subsequent opens leave the backup alone

            backup, = directory.glob(f"{path.name}.v{version}-*")
            self.assertFalse(backup.name.endswith(".partial"))
            self.assertEqual({p.name for p in backup.iterdir()}, {path.name, tasks.path.name})
            if os.name == "posix":
                self.assertEqual(backup.stat().st_mode & 0o077, 0)
                for file in backup.iterdir():
                    self.assertEqual(file.stat().st_mode & 0o077, 0)
            with Brain(backup / path.name, readonly=True) as reader:
                self.assertEqual(reader.db.execute("PRAGMA user_version").fetchone()[0], version)
                self.assertEqual(history(reader.db), rows)
                self.assertTrue(reader.search("marker"))
            self.assertEqual(Checkpoints(directory, db=backup / path.name).latest(), [saved])
            self.assertEqual(tasks.latest(), [saved])


class MigrationTest(Fixture):
    def setUp(self):
        super().setUp()
        self.source = self.write("claude/projects/one/a.jsonl", jsonl(claude("u", "user", "Archive")))
        self.brain.index()
        legacy_index(self.db, 2)
        self.rows = history(self.db)
        self.offsets = self.db.execute("SELECT * FROM checkpoints").fetchall()

    def unchanged(self):
        self.assertEqual(self.db.execute("PRAGMA user_version").fetchone()[0], 2)
        self.assertEqual(self.db.execute("SELECT * FROM checkpoints").fetchall(), self.offsets)
        self.assertEqual(history(self.db), self.rows)
        self.assertNotIn("dialogue", [r[1] for r in self.db.execute("PRAGMA table_info(messages)")])
        self.assertFalse(list(self.root.glob("*.v*-*")))

    def test_failed_second_copy_aborts_the_upgrade_and_retry_succeeds(self):
        tasks = Checkpoints(self.root, db=self.brain.path)
        task = tasks.save("job", goal="Preserve work", progress="Started", next_step="Read it")
        copy = db._copy

        def fail(source, target):
            if source == tasks.path:
                raise OSError("disk full")
            copy(source, target)

        with patch.object(db, "_copy", fail), self.assertRaisesRegex(OSError, "disk full"):
            Brain(self.brain.path)
        self.unchanged()
        with Brain(self.brain.path) as new:
            self.assertEqual(new.index().messages, 0)
            self.assertEqual(history(new.db), self.rows)
        self.assertEqual(tasks.latest(), [task])

    def test_failed_sql_after_column_changes_restores_old_schema(self):
        self.db.execute("CREATE TRIGGER refuse BEFORE DELETE ON checkpoints "
                        "BEGIN SELECT raise(ABORT, 'simulated failure'); END")
        with self.assertRaisesRegex(sqlite3.IntegrityError, "simulated failure"):
            Brain(self.brain.path)
        self.unchanged()

    def test_interrupted_publish_and_locked_writer_both_leave_old_format(self):
        with patch.object(Path, "rename", side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
            Brain(self.brain.path)
        self.unchanged()
        self.db.execute("BEGIN IMMEDIATE")
        with self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
            Brain(self.brain.path, timeout=0.02)
        self.db.execute("ROLLBACK")
        self.unchanged()

    def test_six_writers_take_one_snapshot(self):
        ready = threading.Barrier(6)

        def open_index(_):
            ready.wait(10)
            with Brain(self.brain.path) as writer:
                return writer.db.execute("PRAGMA user_version").fetchone()[0]

        with ThreadPoolExecutor(6) as pool:
            self.assertEqual(list(pool.map(open_index, range(6))), [db.VERSION] * 6)
        backup, = self.root.glob("*.v*-*")
        self.assertEqual([p.name for p in backup.iterdir()], [self.brain.path.name])
        self.assertEqual(history(self.db), self.rows)

    def test_process_loss_after_publication_before_commit(self):
        child = """
import os, sys
from pathlib import Path
from brain import Brain
rename = Path.rename
def crash(path, destination):
    rename(path, destination)
    os._exit(61)
Path.rename = crash
Brain(sys.argv[1])
"""
        result = subprocess.run([sys.executable, "-c", child, self.brain.path], timeout=15)
        self.assertEqual(result.returncode, 61)
        self.assertEqual(self.db.execute("PRAGMA user_version").fetchone()[0], 2)
        self.assertEqual(history(self.db), self.rows)
        backup, = self.root.glob("*.v2-*")
        with Brain(self.brain.path) as retried, Brain(backup / self.brain.path.name, readonly=True) as original:
            self.assertEqual(history(retried.db), self.rows)
            self.assertEqual(history(original.db), self.rows)
            self.assertEqual(original.db.execute("PRAGMA user_version").fetchone()[0], 2)

    def test_stale_writer_cannot_publish_an_offset(self):
        self.db.execute("PRAGMA user_version = 999")
        with self.assertRaises(IndexFormatError):
            self.brain.index()
        with self.assertRaises(IndexFormatError):
            indexer.write(self.db, SourceFile("claude", self.source, "a"), [], {}, 0, b"", (0, 0))
        self.assertEqual(self.db.execute("SELECT * FROM checkpoints").fetchall(), self.offsets)

    def test_unrelated_and_future_databases_are_left_alone(self):
        for version in [0, 1, db.VERSION, 999]:
            path = self.root / f"other-{version}"
            with closing(sqlite3.connect(path)) as conn:
                conn.execute("CREATE TABLE revisions(id)")
                conn.execute(f"PRAGMA user_version = {version}")
            original = path.read_bytes()
            with self.assertRaises(IndexFormatError):
                Brain(path)
            self.assertEqual(path.read_bytes(), original)
        self.unchanged()

    def test_unknown_checkpoint_layout_never_loses_a_column(self):
        self.db.execute("ALTER TABLE checkpoints ADD COLUMN notes TEXT DEFAULT 'keep'")
        with self.assertRaisesRegex(IndexFormatError, "unknown format"):
            Brain(self.brain.path)
        self.assertEqual(self.db.execute("SELECT notes FROM checkpoints").fetchone()[0], "keep")
        self.assertEqual(self.db.execute("PRAGMA user_version").fetchone()[0], 2)
        self.assertFalse(list(self.root.glob("*.v*-*")))
