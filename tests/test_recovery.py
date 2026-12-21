"""Model a writer that pauses at arbitrary byte and transaction boundaries."""

import tempfile
import unittest
from compression import zstd
from pathlib import Path
from unittest.mock import patch

from hypothesis import example, given, settings, strategies as st

from brain import Brain, IndexResult, indexer, open_reference, recall
from brain.sources import SourceFile
from test_brain import Fixture, claude, codex, jsonl, legacy_index


def line(agent, number):
    text = f"word{number}"
    if agent == "claude":
        return jsonl(claude(str(number), "user", text))
    if agent == "codex":
        return jsonl(codex("message", role="user", content=text))
    return jsonl({"type": "message", "id": str(number),
                  "message": {"role": "user", "content": text}})


class Interrupted(Exception):
    pass


def scan(brain, src, stop):
    """The process can vanish after any durable prefix, even after the last commit."""
    write = indexer.write
    commits = 0

    def commit(*args, **kwargs):
        nonlocal commits
        n = write(*args, **kwargs)
        commits += 1
        if commits == stop:
            raise Interrupted
        return n

    try:
        with patch.object(indexer, "write", commit):
            indexer.index_file(brain.db, src, IndexResult())
    except Interrupted:
        pass


class PrefixTest(Fixture):
    def test_existing_v4_rechecks_available_originals_and_preserves_known_gaps(self):
        cwd = str(self.root.resolve())

        def pair(topic):
            return jsonl(claude("u", "user", topic, cwd=cwd),
                         claude("a", "assistant", "Verified the new behaviour.", cwd=cwd))

        self.write("claude/projects/x/clean.jsonl", pair("invoice webhooks"))
        self.write("claude/projects/x/gap.jsonl", pair("delayed retries"))
        missing = self.write("claude/projects/x/gone.jsonl", pair("site colours"))
        self.brain.index()
        missing.unlink()
        self.db.execute("UPDATE sessions SET recall_state = -1 WHERE session_id = 'gap'")
        old = self.db.execute("SELECT id, source_id, text FROM messages ORDER BY id").fetchall()
        self.db.execute("PRAGMA user_version = 4")

        def ask(topic):
            return recall(topic, path=cwd, db=self.brain.path)

        self.assertTrue(self.hits("invoice webhooks"))
        self.assertIsNone(ask("invoice webhooks"))
        with Brain(self.brain.path) as upgraded:
            self.assertIsNone(ask("invoice webhooks"))
            self.assertEqual(upgraded.index().messages, 0)
            self.assertEqual(ask("invoice webhooks").session_id, "clean")
            for topic in ("delayed retries", "site colours"):
                self.assertIsNone(ask(topic))
                self.assertTrue(self.hits(topic))
            self.assertEqual(self.db.execute(
                "SELECT id, source_id, text FROM messages ORDER BY id").fetchall(), old)
            with patch.object(indexer, "open_bytes", side_effect=AssertionError):
                upgraded.index()

    def test_rediscovered_prompt_cannot_be_appended_after_its_own_answer(self):
        cwd = str(self.root.resolve())
        path = "claude/projects/x/a.jsonl"
        question = jsonl(claude("u", "user", "invoice webhooks", cwd=cwd))
        answer = jsonl(claude("a", "assistant", "Use navy on white.", cwd=cwd))
        missed = jsonl(claude("v", "user", "page colour", cwd=cwd)).replace(b'"user"', br'"\u0075ser"')
        file = self.write(path, question + answer)
        self.brain.index()
        ref = recall("invoice webhooks", path=cwd, db=self.brain.path).ref
        original = self.db.execute("SELECT id, text FROM messages ORDER BY id").fetchall()
        self.write(path, question + missed + answer)
        # Interrupt a full replay just before reaching the rediscovered prompt.
        self.db.execute("DELETE FROM checkpoints")
        src = SourceFile("claude", file, "a")
        with patch.object(indexer, "BATCH", 1):
            scan(self.brain, src, 1)
            self.assertIsNone(open_reference(ref, path=cwd, db=self.brain.path))
            scan(self.brain, src, None)
        self.assertTrue(self.hits("page colour"))
        self.assertEqual(self.db.execute("SELECT id, text FROM messages ORDER BY id LIMIT 2").fetchall(),
                         original)
        self.assertIsNone(open_reference(ref, path=cwd, db=self.brain.path))
        self.assertIsNone(recall("invoice webhooks", path=cwd, db=self.brain.path))
        self.assertEqual(self.brain.index(recheck=True).messages, 0)
        self.assertIsNone(recall("invoice webhooks", path=cwd, db=self.brain.path))


class RecoveryTest(unittest.TestCase):
    @settings(max_examples=50, deadline=None)
    @given(st.lists(st.integers(0, 4), min_size=1, max_size=10),
           st.lists(st.integers(0, 4), max_size=10), st.booleans(),
           st.integers(1, 4), st.integers(1, 4))
    @example([0, 1], [0, 2, 1], False, 1, 1)
    @example([0, 1], [0, 0, 1, 2], False, 1, 1)
    @example([0, 1], [0], False, 1, 1)
    @example([1, 3, 2], [3, 1, 2], False, 2, 1)
    def test_replay_requires_old_distinct_keys_to_be_a_prefix(self, before, changes, append, batch, stop):
        after = before + changes if append else changes
        old = list(dict.fromkeys(before))
        expected = old == list(dict.fromkeys(after))[:len(old)]
        with tempfile.TemporaryDirectory() as tmp, patch.object(indexer, "BATCH", batch):
            src = SourceFile("claude", Path(tmp) / "transcript", "demo")
            with Brain(Path(tmp) / "index.db") as brain:
                src.path.write_bytes(b"".join(line("claude", n) for n in before))
                scan(brain, src, None)
                brain.db.execute("DELETE FROM checkpoints")
                src.path.write_bytes(b"".join(line("claude", n) for n in after))
                scan(brain, src, stop)
                scan(brain, src, None)
                state = brain.db.execute("SELECT recall_state FROM sessions").fetchone()[0]
                self.assertEqual(state, 1 if expected else -1)
                self.check_prefix(brain, before + after)

    @settings(max_examples=50, deadline=None)
    @given(st.sampled_from(["claude", "codex", "pi", "codex.zst"]),
           st.lists(st.integers(0, 12), min_size=2, max_size=16),
           st.integers(1, 4), st.integers(1, 5), st.integers(0, 60))
    @example("claude", [1, 2, 3, 4, 5], 2, 1, 0)
    @example("codex.zst", [1, 2, 2, 3], 1, 2, 11)
    @example("pi", [0, 1, 0, 2], 1, 1, 1)
    def test_restart_converges(self, kind, numbers, batch, stop, torn):
        agent = kind.split(".")[0]
        with tempfile.TemporaryDirectory() as tmp, patch.object(indexer, "BATCH", batch):
            root = Path(tmp)
            transcript = root / kind
            src = SourceFile(agent, transcript, "demo")
            lines = [line(agent, n) for n in numbers]
            pending = line(agent, 99)
            data = b"".join(lines) + pending[:torn]
            compressed = kind.endswith(".zst")
            transcript.write_bytes(zstd.compress(data) if compressed else data)

            with Brain(root / "index.db") as first:
                scan(first, src, stop)
                cp = first.db.execute("SELECT offset FROM checkpoints").fetchone()
                consumed = data[:cp[0]]
                self.assertTrue(consumed.endswith(b"\n"))
                self.assertEqual(consumed, b"".join(lines[:consumed.count(b"\n")]))
                self.check_prefix(first, numbers[:consumed.count(b"\n")])

            with Brain(root / "index.db") as retry:
                scan(retry, src, None)  # no size, path or mtime change
                self.check_prefix(retry, numbers)
                with patch.object(indexer, "open_bytes", side_effect=AssertionError):
                    scan(retry, src, None)  # a settled file is skipped, even with a torn line
                full = data + pending[torn:]
                transcript.write_bytes(zstd.compress(full) if compressed else full)
                scan(retry, src, None)
                self.check_prefix(retry, [*numbers, 99])

    def check_prefix(self, brain, numbers):
        expected = [f"word{n}" for n in dict.fromkeys(numbers)]
        session = brain.session("demo")
        self.assertEqual([m.text for m in brain.messages(session)], expected)
        self.assertEqual(session.messages, len(expected))
        self.assertCountEqual([h.snippet for h in brain.search("word*", per_session=100)],
                              [f"[{word}]" for word in expected])

    def test_upgrade_repairs_an_already_interrupted_scan(self):
        for compressed in (False, True):
            with self.subTest(zstd=compressed), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "index.db"
                src = SourceFile("codex", path.with_suffix(".zst" if compressed else ".jsonl"), "demo")
                data = line("codex", 1) + line("codex", 2)
                src.path.write_bytes(zstd.compress(data) if compressed else data)
                with Brain(path) as writer, patch.object(indexer, "BATCH", 1):
                    scan(writer, src, 1)
                    writer.db.execute("UPDATE checkpoints SET size = ?", (src.path.stat().st_size,))
                    legacy_index(writer.db, 2)
                with Brain(path, readonly=True) as reader:
                    self.check_prefix(reader, [1])
                    self.assertEqual(reader.db.execute("PRAGMA user_version").fetchone()[0], 2)
                with Brain(path) as repaired:
                    scan(repaired, src, None)
                    self.check_prefix(repaired, [1, 2])
                    self.assertEqual(repaired.db.execute("PRAGMA user_version").fetchone()[0], 5)
