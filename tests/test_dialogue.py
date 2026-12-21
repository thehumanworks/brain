"""Eligibility depends on the source record. Raw history stays available for inspection."""

from itertools import product
from unittest.mock import patch

from hypothesis import given, settings, strategies as st

from brain import Brain, Checkpoints, indexer, open_reference, recall
from brain.retrieval import _turns
from brain.sources import SourceFile
from test_brain import Fixture, claude, codex, jsonl, legacy_index
from test_records import CLAUDE, CODEX, PI, pi_message
from test_recovery import scan


class DialogueTest(Fixture):
    def setUp(self):
        super().setUp()
        self.top = self.root.resolve()
        self.cwd = str(self.top)

    def claude(self, *args):
        return claude(*args, cwd=self.cwd)

    def ask(self, text="invoice webhooks"):
        return recall(text, path=self.top, db=self.brain.path)

    def test_missing_timestamp_cannot_move_a_request_above_the_previous_reply(self):
        first = "Use a unique delivery ID."
        second = "Use navy on the white background."
        self.write(CLAUDE, jsonl(
            self.claude("one", "user", "invoice webhooks"),
            self.claude("two", "assistant", first)))
        self.brain.index()
        ref = self.ask().ref
        self.write(CLAUDE, jsonl(
            claude("three", "user", "site colours", ts=None, cwd=self.cwd),
            self.claude("four", "assistant", second)), append=True)
        self.brain.index()
        self.assertEqual(self.ask().text, first)
        self.assertEqual(self.ask("site colours").text, second)
        self.assertEqual(open_reference(ref, path=self.top, db=self.brain.path).text, first)
        self.assertEqual(self.brain.brief("a").last_prompt, "site colours")

    def test_all_turn_pairings_are_independent_of_provider_clocks(self):
        lines = [("user", "invoice webhooks"), ("assistant", "Store the delivery ID."),
                 ("user", "site colours"), ("assistant", "Use navy on white.")]
        self.write(CLAUDE, jsonl(*(self.claude(str(i), *row) for i, row in enumerate(lines))))
        self.brain.index()
        ids = [row[0] for row in self.db.execute("SELECT id FROM messages ORDER BY id")]
        for times in product((None, 1, 2, 3), repeat=4):
            self.db.executemany("UPDATE messages SET ts = ? WHERE id = ?", zip(times, ids))
            actual = list(_turns(self.db, "claude", "a", set(ids)))
            self.assertEqual(actual, [(ids[0], ids[1]), (ids[2], ids[3])], times)

    @settings(max_examples=100, deadline=None)
    @given(st.lists(st.tuples(st.sampled_from([
        ("user", "text", 1), ("user", "text", 0), ("assistant", "text", 1),
        ("assistant", "text", 0), ("assistant", "tool_call", 0), ("tool", "tool_result", 0),
        ("assistant", "thinking", 0), ("system", "context", 0)]), st.booleans()), max_size=60))
    def test_hit_range_agrees_with_partitioning_the_whole_transcript(self, records):
        self.db.execute("DELETE FROM messages")
        rows = [(i, *row) for i, (row, _) in enumerate(records, 1)]
        self.db.executemany("INSERT INTO messages (id, agent, session_id, source_id, role, kind, text, dialogue) "
                            "VALUES (?1, 'pi', 'demo', ?1, ?2, ?3, 'sample', ?4)", rows)
        hits = {i for i, (_, chosen) in enumerate(records, 1) if chosen}
        # Split at every request, including ineligible ones. Ignore only context
        # when finding the last action within each resulting slice.
        starts = [i for i, row in enumerate(rows) if row[1] == "user"]
        expected = []
        for left, right in zip(starts, starts[1:] + [len(rows)]):
            prompt = rows[left]
            end = next(row for row in reversed(rows[left:right]) if row[1] != "system")
            if prompt[3] and end[1:] == ("assistant", "text", 1) and hits.intersection((prompt[0], end[0])):
                expected.append((prompt[0], end[0]))
        self.assertEqual(list(_turns(self.db, "pi", "demo", hits)), expected)

    def test_one_hit_does_not_materialize_thousands_of_unrelated_rows(self):
        self.db.executemany("INSERT INTO messages (id, agent, session_id, source_id, role, kind, text, dialogue) "
                            "VALUES (?1, 'pi', 'demo', ?1, ?2, 'text', 'sample', 1)",
                            ((i, "user" if i % 2 else "assistant") for i in range(1, 2001)))
        count = 0

        def observed(cursor, row):
            nonlocal count
            count += 1
            return row

        self.db.row_factory = observed
        self.assertEqual(list(_turns(self.db, "pi", "demo", {1000})), [(999, 1000)])
        self.assertEqual(count, 3)  # one pair of limits, the request and its reply

    def test_mixed_claude_text_never_scores_as_a_reply_or_prompt(self):
        self.write(CLAUDE, jsonl(
            self.claude("u", "user", "Check the status"),
            self.claude("a", "assistant", [{"type": "text", "text": "I'll run a check."},
                                       {"type": "tool_use", "name": "Bash",
                                        "input": {"command": "echo invoice webhooks"}}]),
            self.claude("b", "user", [{"type": "text", "text": "Check this"},
                                 {"type": "tool_result", "content": "avatar cache"}]),
            self.claude("c", "assistant", "The unrelated task completed.")))
        self.brain.index()
        self.assertTrue(self.hits("invoice webhooks"))
        self.assertTrue(self.hits("avatar cache"))
        self.assertIsNone(self.ask())
        self.assertIsNone(self.ask("avatar cache"))
        self.assertEqual(self.brain.brief("a").prompts, 1)

    def test_codex_commentary_is_searchable_but_only_final_is_evidence(self):
        self.write(CODEX, jsonl(
            {"type": "session_meta", "payload": {"cwd": self.cwd}},
            codex("message", role="user", content="Fix invoice webhooks"),
            codex("message", role="assistant", phase="commentary", content="I will inspect the ledger.")))
        self.brain.index()
        self.assertTrue(self.hits("inspect ledger"))
        self.assertIsNone(self.ask())
        self.assertIsNone(self.brain.brief("b").outcome)
        answer = "Persist delivery IDs before acknowledging."
        self.write(CODEX, jsonl(codex("message", role="assistant", phase="final_answer", content=answer)),
                   append=True)
        self.brain.index()
        self.assertEqual(self.ask().text, answer)
        self.assertEqual(self.brain.brief("b").outcome, answer)

    def test_pi_abort_and_error_do_not_qualify_even_with_text(self):
        entries = [{"type": "session", "cwd": self.cwd}]
        for n, reason in enumerate(("error", "aborted", "length", "toolUse")):
            answer = pi_message(str(n), "A truncated and unverified answer.")
            answer["message"]["stopReason"] = reason
            entries.extend([{"type": "message", "id": f"u{n}",
                             "message": {"role": "user", "content": "invoice webhooks"}}, answer])
        self.write(PI, jsonl(*entries))
        self.brain.index()
        self.assertTrue(self.hits("truncated"))
        self.assertIsNone(self.ask())

    def test_unsettled_scans_and_detected_gaps_cannot_supply_context(self):
        transcript = self.write(CLAUDE, jsonl(
            self.claude("u", "user", "invoice webhooks"),
            self.claude("a", "assistant", "Webhooks are safe to replay."),
            self.claude("next", "user", "Something new")))
        src = SourceFile("claude", transcript, "a")
        with patch.object(indexer, "BATCH", 2):
            scan(self.brain, src, 1)
            self.assertTrue(self.hits("replay"))
            self.assertIsNone(self.ask())
            scan(self.brain, src, None)
        self.assertIsNotNone(self.ask())
        self.write(CLAUDE, jsonl({"type": "user", "message": ["invalid"]},
                                 self.claude("b", "assistant", "This reply belongs to someone else.")), append=True)
        with patch.object(indexer, "BATCH", 1):
            self.assertTrue(self.brain.index().errors)
        self.assertIsNone(self.ask("Something new"))
        self.assertIsNone(self.ask())
        self.assertTrue(self.hits("replay"))

    def test_upgrade_rechecks_originals_without_renumbering_or_resurrecting_missing_history(self):
        self.write(CLAUDE, jsonl(
            self.claude("u", "user", "invoice webhooks"),
            self.claude("a", "assistant", "A delivery key prevented replays."),
            self.claude("new", "user", "What next?"),
            self.claude("mix", "assistant", [{"type": "text", "text": "Which service?"},
                                         {"type": "tool_use", "name": "Read",
                                          "input": {"path": "avatar cache"}}])))
        deleted = self.write(CODEX, jsonl(
            {"type": "session_meta", "payload": {"cwd": self.cwd}},
            codex("message", role="user", content="cursor pagination"),
            codex("message", role="assistant", content="Sort by timestamp and ID.")))
        self.brain.index()
        before = self.db.execute("SELECT id, source_id, text FROM messages ORDER BY id").fetchall()
        stored = Checkpoints(self.top, db=self.brain.path)
        stored.save("test", goal="Run smoke suite", progress="Created", next_step="Run")
        deleted.unlink()
        legacy_index(self.db, 3)
        self.assertIsNone(self.ask())  # read-only, before schema migration
        self.assertTrue(self.hits("avatar cache"))
        self.assertEqual(self.db.execute("PRAGMA user_version").fetchone()[0], 3)
        with Brain(self.brain.path) as upgraded:
            self.assertIsNone(self.ask())  # migrated but source records not yet checked
            self.assertEqual(upgraded.index().messages, 0)
            self.assertEqual(self.ask().text, "A delivery key prevented replays.")
            self.assertIsNone(self.ask("avatar cache"))
            self.assertIsNone(self.ask("cursor pagination"))
            self.assertTrue(upgraded.search("cursor pagination"))
            self.assertEqual(upgraded.db.execute(
                "SELECT id, source_id, text FROM messages ORDER BY id").fetchall(), before)
            self.assertEqual(stored.resume("test").revision, 1)
            with patch.object(indexer, "open_bytes", side_effect=AssertionError):
                upgraded.index()

    def test_reusing_a_timestamp_free_key_cannot_bless_different_content(self):
        start = [{"type": "session", "cwd": self.cwd},
                 {"type": "message", "id": "u", "message": {"role": "user", "content": "invoice webhooks"}}]
        self.write(PI, jsonl(*start, pi_message("a", "The original text stays in history.")))
        self.brain.index()
        legacy_index(self.db, 2)
        self.write(PI, jsonl(*start, pi_message("a", "A replacement with a colliding ID.")))
        with Brain(self.brain.path) as upgraded:
            upgraded.index()
        self.assertTrue(self.hits("original text"))
        self.assertIsNone(self.ask())
