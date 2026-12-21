"""A message reference must narrow a lookup, even when stale or ambiguous."""

import io
import json
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch

from hypothesis import given, settings, strategies as st

from brain import AmbiguousSession, BrainError, Message, MessageNotFound, SessionNotFound
from brain.cli import main
from test_brain import Fixture, claude, jsonl


class ReplayTest(Fixture):
    def setUp(self):
        super().setUp()
        self.write("claude/projects/x/shared.jsonl", jsonl(
            claude("u", "user", "old request"), claude("a", "assistant", "first answer")))
        self.write("pi/sessions/x/date_shared.jsonl", jsonl(
            {"type": "message", "id": "1", "timestamp": "2026-11-01T00:00:00Z",
             "message": {"role": "user", "content": "new request"}}))
        self.brain.index()
        self.hit = self.hits("old")[0]

    def test_exact_ids_need_the_right_agent(self):
        with self.assertRaises(AmbiguousSession):
            self.brain.session("shared")
        for ref in ("%", "s_ared", ""):
            with self.assertRaises(SessionNotFound):
                self.brain.session(ref)
        self.assertEqual(self.brain.brief(self.hit).outcome, "first answer")

        with redirect_stdout(io.StringIO()) as out:
            main(["--db", str(self.brain.path), "show", "shared", "--agent", "claude",
                  "--at", str(self.hit.id), "-C", "0", "--json"])
        data = json.loads(out.getvalue())
        self.assertEqual(data["session"]["agent"], "claude")
        self.assertEqual([m["text"] for m in data["messages"]], ["old request"])

    def test_old_exact_id_wins_even_outside_the_ten_newest(self):
        self.db.executemany("INSERT INTO sessions (agent, session_id, path, updated_at) "
                            "VALUES ('pi', ?, 'x', ?)",
                            [(f"prefix{i}", i) for i in range(15)] + [("prefix", -1)])
        self.assertEqual(self.brain.session("prefix").session_id, "prefix")

    def test_missing_or_foreign_anchor_cannot_expand_to_the_whole_conversation(self):
        other = self.brain.session("shared", agent="pi")
        for anchor in (self.hit.id, 9999, 2**64):
            with self.assertRaises(MessageNotFound):
                self.brain.messages(other, at=anchor)
            with self.assertRaises(MessageNotFound):
                self.brain.page(other, anchor=anchor)
            with redirect_stdout(io.StringIO()) as out, self.assertRaisesRegex(SystemExit, "no message"):
                main(["--db", str(self.brain.path), "show", "shared", "--agent", "pi",
                      "--at", str(anchor), "--json"])
            self.assertEqual(out.getvalue(), "")
        with self.assertRaises(BrainError):
            self.brain.messages(other, at=self.hit.id, context=-1)

    def test_read_commands_cannot_create_or_upgrade_an_index(self):
        missing = self.root / "missing.db"
        self.db.execute("PRAGMA user_version = 2")
        for cmd in (["search", "old"], ["list"], ["show", "shared", "--agent", "pi"], ["stats"]):
            with self.assertRaisesRegex(SystemExit, "no index"):
                main(["--db", str(missing), *cmd])
            self.assertFalse(missing.exists())
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                main(["--db", str(self.brain.path), *cmd])
            self.assertEqual(self.db.execute("PRAGMA user_version").fetchone()[0], 2)

    @settings(max_examples=80, deadline=None)
    @given(st.lists(st.tuples(st.one_of(st.none(), st.integers(-2, 2)), st.booleans()),
                    min_size=1, max_size=40),
           st.integers(0, 39), st.integers(0, 10), st.booleans())
    def test_windows_match_a_filtered_slice(self, records, index, context, tools):
        self.db.execute("DELETE FROM messages WHERE session_id = 'window'")
        self.db.execute("INSERT OR IGNORE INTO sessions (agent, session_id, path) "
                        "VALUES ('pi', 'window', 'x')")
        self.db.executemany("INSERT INTO messages (id, agent, session_id, source_id, ts, "
                            "role, kind, text) VALUES (?, 'pi', 'window', ?, ?, 'assistant', ?, 'x')",
                            [(100+i, str(i), ts, "tool_call" if tool else "text")
                             for i, (ts, tool) in enumerate(records)])
        anchor = index % len(records)
        ids = [i for i, (_, tool) in enumerate(records) if tools or not tool or i == anchor]
        ids.sort(key=lambda i: (records[i][0] is not None, records[i][0], i))
        pos = ids.index(anchor)
        expected = ids[max(0, pos-context):pos+context+1]
        with patch("brain.query.Message", wraps=Message) as materialize:
            rows = self.brain.messages("window", at=100+anchor, context=context, tools=tools)
        self.assertEqual([r.id-100 for r in rows], expected)
        self.assertEqual(materialize.call_count, len(expected))
