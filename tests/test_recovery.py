"""Model a writer that pauses at arbitrary byte and transaction boundaries."""

import tempfile
import unittest
from compression import zstd
from pathlib import Path
from unittest.mock import patch

from hypothesis import example, given, settings, strategies as st

from brain import Brain, IndexResult, indexer
from brain.sources import SourceFile
from test_brain import claude, codex, jsonl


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


class RecoveryTest(unittest.TestCase):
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
                    writer.db.execute("PRAGMA user_version = 2")
                with Brain(path, readonly=True) as reader:
                    self.check_prefix(reader, [1])
                    self.assertEqual(reader.db.execute("PRAGMA user_version").fetchone()[0], 2)
                with Brain(path) as repaired:
                    scan(repaired, src, None)
                    self.check_prefix(repaired, [1, 2])
                    self.assertEqual(repaired.db.execute("PRAGMA user_version").fetchone()[0], 3)
