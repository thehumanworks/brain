"""Malformed transcript data is local to a record. Storage errors still abort a batch."""

import sqlite3
from compression import zstd
from unittest.mock import patch

from hypothesis import given, settings, strategies as st

from brain import indexer, recall
from test_brain import Fixture, claude, codex, jsonl


CLAUDE = "claude/projects/x/a.jsonl"
CODEX = "codex/sessions/2026/10/28/rollout-2026-10-28T10-00-00-b.jsonl"
PI = "pi/sessions/x/start_c.jsonl"


def pi_message(id, content):
    return {"type": "message", "id": id, "message": {"role": "assistant", "content": content}}


class RecordTest(Fixture):
    def test_unreadable_user_turn_never_borrows_the_previous_prompt(self):
        cwd = str(self.root.resolve())
        self.write(CLAUDE, jsonl(claude("u", "user", "invoice webhooks", cwd=cwd),
                                 claude("v", "user", [], cwd=cwd),
                                 claude("a", "assistant", "Use navy on white.", cwd=cwd)))
        self.write(CODEX, jsonl({"type": "session_meta", "payload": {"cwd": cwd}},
                                codex("message", role="user", content="delayed retries"),
                                codex("message", role="user", content=[{"type": "unknown"}]),
                                codex("message", role="assistant", content="Add a footer to the page.")))
        self.write(PI, jsonl({"type": "session", "cwd": cwd},
                             {"type": "message", "message": {"role": "user", "content": "tenant header"}},
                             {"type": "message", "message": {"role": "user", "content": None}},
                             pi_message("answer", "Keep the first column.")))
        self.assertEqual(len(self.brain.index().errors), 3)
        for query in ("invoice webhooks", "delayed retries", "tenant header"):
            self.assertTrue(self.hits(query))
            self.assertIsNone(recall(query, path=cwd, db=self.brain.path))

    def test_empty_claude_tool_receipt_is_not_a_lost_request(self):
        cwd = str(self.root.resolve())
        self.write(CLAUDE, jsonl(
            claude("u", "user", "invoice webhooks", cwd=cwd),
            claude("t", "assistant", [{"type": "tool_use", "name": "Bash", "input": {}}], cwd=cwd),
            claude("r", "user", [{"type": "tool_result", "content": ""}], cwd=cwd),
            claude("a", "assistant", "Store the delivery ID.", cwd=cwd)))
        self.assertEqual(self.brain.index().errors, [])
        self.assertEqual(recall("invoice webhooks", path=cwd, db=self.brain.path).text, "Store the delivery ID.")

    def test_broken_lines_without_a_type_block_automatic_pairing(self):
        cwd = str(self.root.resolve())
        self.write(CLAUDE, jsonl(claude("u", "user", "invoice webhooks", cwd=cwd))
                   + b'{"truncated"\n' + jsonl(claude("a", "assistant", "Use navy on white.", cwd=cwd)))
        self.write(CODEX + ".zst", zstd.compress(jsonl(
            {"type": "session_meta", "payload": {"cwd": cwd}},
            codex("message", role="user", content="delayed retries"))
            + b'broken\n' + jsonl(codex("message", role="assistant", content="Add a footer to the page."))))
        result = self.brain.index()
        self.assertEqual((len(result.errors), result.messages), (2, 4))
        for query in ("invoice webhooks", "delayed retries"):
            self.assertTrue(self.hits(query))
            self.assertIsNone(recall(query, path=cwd, db=self.brain.path))

    def test_json_escapes_in_type_names_preserve_turn_boundaries(self):
        cwd = str(self.root.resolve())
        self.write(CLAUDE, jsonl(claude("u", "user", "invoice webhooks", cwd=cwd))
                   + jsonl(claude("v", "user", "page colour", cwd=cwd)).replace(b'"user"', br'"\u0075ser"')
                   + jsonl(claude("a", "assistant", "Use navy on white.", cwd=cwd)))
        self.write(CODEX, jsonl({"type": "session_meta", "payload": {"cwd": cwd}},
                                {"type": "unrelated", "payload": "unused"},
                                codex("message", role="user", content="delayed retries"))
                   + jsonl(codex("message", role="user", content="page layout")).replace(
                       b'"response_item"', br'"\u0072esponse_item"')
                   + jsonl(codex("message", role="assistant", content="Add a footer to the page.")))
        self.assertEqual(self.brain.index().errors, [])
        for query in ("invoice webhooks", "delayed retries"):
            self.assertIsNone(recall(query, path=cwd, db=self.brain.path))
        for query, sid in (("page colour", "a"), ("page layout", "b")):
            self.assertEqual(recall(query, path=cwd, db=self.brain.path).session_id, sid)

    def test_bad_payload_cannot_hide_later_replies_or_leak_into_diagnostics(self):
        first = jsonl(codex("message", role="user", content="Which retry?"))
        bad = jsonl({"type": "response_item", "payload": ["private"]},
                    {"type": "session_meta", "payload": {"cwd": ["private"]}},
                    codex("reasoning", summary=[{"text": ["private"]}]),
                    codex("message", role="assistant", content="private\ud800"))
        last = jsonl(codex("message", role="assistant", content="Keep one retry only."))
        self.write(CODEX + ".zst", zstd.compress(first + bad + last))
        self.write(CLAUDE, jsonl(claude("1", "user", "unrelated")))
        self.write("codex/session_index.jsonl", jsonl({"id": "b", "thread_name": "private\ud800"},
                                                     {"id": "b", "thread_name": "Retries"}))
        result = self.brain.index()
        self.assertEqual(result.messages, 3)
        self.assertEqual(self.texts("b"), ["Which retry?", "Keep one retry only."])
        self.assertEqual(self.brain.session("b").title, "Retries")
        self.assertEqual(len(result.errors), 2)
        self.assertIn("skipped 4", result.errors[0])
        self.assertIn(f"byte {len(first)}", result.errors[0])
        self.assertNotIn("private", " ".join(result.errors))
        self.assertEqual(self.hits("private"), [])
        again = self.brain.index()
        self.assertEqual((again.messages, again.errors), (0, []))

    def test_malformed_block_is_never_partly_indexed_and_torn_tail_retries(self):
        self.write(PI, jsonl(pi_message("bad", [
            {"type": "text", "text": "private prefix"},
            {"type": "text", "text": "private \ud800"},
        ]), pi_message("ok", "Pi survived")))
        torn = jsonl(claude("later", "user", "The tail"))
        self.write(CLAUDE, b'{"type":"user",\xff\n' + jsonl(
            {"type": "user", "message": 2}, claude("c", "user", [{"type": "text", "text": 42}]),
            claude("d", "user", "Claude survived")) + torn[:-1])
        result = self.brain.index()
        self.assertEqual(len(result.errors), 2)
        self.assertEqual(self.texts("a"), ["Claude survived"])
        self.assertEqual(self.texts("c"), ["Pi survived"])
        self.assertFalse(self.hits("private"))
        self.write(CLAUDE, torn[-1:], append=True)
        self.assertEqual(self.brain.index().messages, 1)
        self.assertEqual(self.texts("a"), ["Claude survived", "The tail"])

    def test_database_and_parser_faults_cannot_be_skipped_as_bad_input(self):
        self.write(PI, jsonl(pi_message("a", "first")))
        with patch.dict(indexer.PARSERS, pi=lambda *_: 1 / 0):
            with self.assertRaises(ZeroDivisionError):
                self.brain.index()
        self.db.execute("CREATE TRIGGER refuse BEFORE INSERT ON messages "
                        "BEGIN SELECT RAISE(ABORT, 'storage failed'); END")
        with self.assertRaisesRegex(sqlite3.IntegrityError, "storage failed"):
            self.brain.index()
        self.assertFalse(self.db.in_transaction)
        self.assertFalse(self.db.execute("SELECT 1 FROM checkpoints").fetchall())
        self.db.execute("DROP TRIGGER refuse")
        self.assertEqual(self.brain.index().messages, 1)

    @settings(max_examples=60, deadline=None)
    @given(st.recursive(st.none() | st.integers() | st.text(max_size=16),
                        lambda child: st.lists(child, max_size=3)
                        | st.dictionaries(st.sampled_from(["type", "text", "content", "role"]),
                                          child, max_size=3), max_leaves=8))
    def test_unexpected_json_shapes_leave_all_three_readers_usable(self, value):
        # Each generated append has a new sentinel. A previous trial cannot satisfy this one.
        suffix = str(self.db.execute("SELECT count(*) FROM messages").fetchone()[0])
        self.write(CLAUDE, jsonl({"type": "assistant", "message": value},
                                 claude("xx", "assistant", [{"type": "thinking", "thinking": value}]),
                                 claude("ok", "user", "keptclaude" + suffix)), append=True)
        self.write(CODEX, jsonl({"type": "response_item", "payload": value},
                                codex("reasoning", summary=value),
                                codex("message", role="user", content=[{"type": "text", "text": value}]),
                                codex("message", role="user", content="keptcodex" + suffix)), append=True)
        self.write(PI, jsonl({"type": "message", "message": value},
                             {"type": "compaction", "summary": value},
                             pi_message("end" + suffix, "keptpi" + suffix)), append=True)
        self.brain.index()
        for sid, marker in (("a", "keptclaude"), ("b", "keptcodex"), ("c", "keptpi")):
            self.assertEqual(marker + suffix, self.texts(sid)[-1])
        self.assertEqual(self.brain.index().messages, 0)
