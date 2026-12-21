import io
import json
import os
import shlex
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

from hypothesis import given, settings, strategies as st

from brain import Checkpoints, ReplyMatch, TaskMatch, recall, retrieval
from brain.cli import main
from brain.retrieval import _candidate, _supported
from recall_eval import CASES, SILENT, corpus
from test_brain import Fixture, claude, codex, jsonl
from test_project import git
from test_records import CODEX


class RetrievalQualityTest(unittest.TestCase):
    @given(st.lists(st.booleans(), min_size=2, max_size=16),
           st.integers(0, 65535), st.lists(st.integers(0, 65535), max_size=8))
    def test_partial_support_cannot_improve_by_adding_rivals(self, signals, mask, rivals):
        terms = {str(i): strong for i, strong in enumerate(signals)}

        def select(bits):
            return tuple(t for t in terms if bits & (1 << int(t)))

        matched = select(mask)
        if not _candidate(terms, matched):
            return
        self.assertTrue({t for t, strong in terms.items() if strong} <= set(matched))
        others = [select(bits) for bits in rivals]
        if _supported(terms, matched, others):
            self.assertTrue(_supported(terms, matched, others[:-1]))
            if len(matched) * 4 < len(terms) * 3:
                self.assertTrue(any(signals))
                self.assertGreaterEqual(len(matched), 3)
                self.assertGreaterEqual(len(matched) * 2, len(terms))
                self.assertGreaterEqual(len(set(matched).difference(*others)), 2)

    def test_evidence_and_abstention_floor(self):
        with corpus() as (f, top):
            hits = 0
            for query, session, marker in CASES:
                with self.subTest(query=query):
                    match = recall(query, path=top, db=f.brain.path)
                    if match is None:
                        continue
                    self.assertIsInstance(match, ReplyMatch)
                    self.assertEqual(match.session_id, session)
                    self.assertIn(marker, match.text)
                    reference = f.brain.session(match.session_id, agent=match.agent)
                    message, = f.brain.messages(reference, at=match.id, context=0, tools=False)
                    self.assertIn(marker, message.text)
                    self.assertEqual((message.role, message.kind), ("assistant", "text"))
                    hits += 1
            self.assertGreaterEqual(hits, 14)
            for query in SILENT:
                with self.subTest(irrelevant=query):
                    self.assertIsNone(recall(query, path=top, db=f.brain.path))

    def test_partial_overlap_or_missing_named_artifact_is_not_enough(self):
        with corpus() as (f, top):
            for query in ("fix duplicate invoice amounts", "invoice invoice invoice",
                          "debug browser sessions expire src/other.py", "avatar cache tenant updateUser",
                          "webhook", "123 456 !", "x " * 2049 + "EADDRINUSE",
                          " ".join(f"term{i}" for i in range(17))):
                with self.subTest(query=query[:60]):
                    self.assertIsNone(recall(query, path=top, db=f.brain.path))


class RecallTest(Fixture):
    query = "invoice webhooks"
    reply = "Deduplicate each request by delivery ID."

    def setUp(self):
        super().setUp()
        self.top = self.root.resolve() / "app"
        self.top.mkdir()
        self.store = Checkpoints(self.top, db=self.brain.path)

    def ask(self, query=None, **kwargs):
        return recall(self.query if query is None else query, path=self.top, db=self.brain.path,
                      **kwargs)

    def conversation(self, sid, *lines, top=None):
        parts = lines or [("user", self.query), ("assistant", self.reply)]
        self.write(f"claude/projects/x/{sid}.jsonl", jsonl(*(
            claude(str(i), r, t, cwd=str(top or self.top)) for i, (r, t) in enumerate(parts))))

    @given(st.integers(1, 16), st.lists(st.tuples(st.sampled_from(["codex", "pi"]),
                                                   st.integers(1, 12).map(str)), max_size=100))
    def test_hit_window_includes_the_top_hits_and_first_hit_of_each_top_session(self, limit, keys):
        rows = [(a, s, i) for i, (a, s) in enumerate(keys)]
        found, additional = retrieval._window(self.db, rows, limit)
        expected_sessions = list(dict.fromkeys(keys))[:limit]
        selected = set(range(min(limit, len(keys))))
        expected = selected | {keys.index(key) for key in expected_sessions}
        self.assertEqual(list(found), expected_sessions)
        self.assertEqual(additional, set(expected_sessions) - set(keys[:limit]))
        self.assertEqual({i for hits in found.values() for i in hits}, expected)
        self.assertLessEqual(len(expected), 2 * limit - 1)

    @settings(max_examples=50, deadline=None)
    @given(st.lists(st.tuples(st.booleans(), st.integers(3, 4), st.integers(0, 3)), max_size=10))
    def test_rivals_can_only_suppress_the_existing_answer(self, cases):
        words = ("invoice", "webhooks", "ledger", "delivery")
        choices = []
        all_replies = []
        for i, (extra, score, text) in enumerate(cases):
            reply = retrieval._Rival if extra else ReplyMatch
            item = reply("pi", str(i), i + 1, i, f"Report number {text} is complete.", words[:score])
            if not extra:
                choices.append(item)
            all_replies.append(item)
        with patch.object(retrieval, "_replies", side_effect=[choices, all_replies]):
            before, after = self.ask(" ".join(words)), self.ask(" ".join(words))
        if after is not None:
            self.assertIs(type(after), ReplyMatch)
            self.assertEqual(after, before)

    def test_exclusions_precede_the_candidate_limit(self):
        outside = self.top.parent / "outside"
        outside.mkdir()
        for i in range(66):
            self.conversation(f"outside{i}", ("user", self.query),
                              ("assistant", self.query * 3), top=outside)
        self.conversation("host/subagents/nested")
        self.conversation("bridge", ("user", self.query), ("assistant", [
            {"type": "tool_use", "name": "mcp__custom-tools__read", "input": {}}]),
            ("assistant", self.reply))
        self.conversation("first")
        self.brain.index()
        self.assertEqual(self.ask().session_id, "first")
        self.assertIsNone(self.ask(exclude=["first"]))
        with patch.dict(os.environ, {"CODEX_THREAD_ID": "first"}):
            self.assertIsNone(self.ask())

    def test_later_answer_within_session_and_disagreement_between_sessions(self):
        self.conversation("one", ("user", self.query), ("assistant", "Do not log delivery IDs."),
                          ("user", self.query), ("assistant", self.reply))
        self.brain.index()
        self.assertEqual(self.ask().text, self.reply)
        self.conversation("copy")
        self.brain.index()
        self.assertEqual(self.ask().text, self.reply)
        self.conversation("two", ("user", self.query), ("assistant", "Deduplicate only by invoice ID."))
        self.brain.index()
        self.assertIsNone(self.ask())

    def test_a_long_session_cannot_crowd_out_another_agents_objection(self):
        turns = [("user", f"{self.query} {i}") for i in range(100)]
        self.conversation("long", *turns, ("assistant", self.reply))
        self.brain.index()
        selected = self.ask()
        self.assertEqual(selected.session_id, "long")
        self.write(CODEX, jsonl(
            {"type": "session_meta", "payload": {"cwd": str(self.top)}},
            codex("message", role="user", content="Investigate invoice webhooks delivery in the payments ledger"),
            codex("message", role="assistant", content="Use only the invoice ID.")))
        self.brain.index()
        self.assertIsNone(self.ask())
        self.assertEqual(self.ask(exclude=["b"]), selected)

    def test_a_displaced_session_can_never_supply_a_new_hint(self):
        # The first 64 hits have no answer at all. The only completed turn
        # belongs to a session outside the selection window.
        self.conversation("unfinished", *(("user", f"{self.query} {i}") for i in range(100)))
        self.conversation("other", ("user", "Investigate invoice webhooks delivery in the payments ledger"),
                          ("assistant", self.reply))
        self.brain.index()
        self.assertIsNone(self.ask())
        self.assertEqual(self.ask(exclude=["unfinished"]).session_id, "other")

    def test_identical_answer_outside_the_cutoff_cannot_change_the_reference(self):
        self.conversation("long", *(("user", f"{self.query} {i}") for i in range(100)),
                          ("assistant", self.reply))
        self.brain.index()
        before = self.ask()
        self.conversation("elsewhere", ("user", "Investigate invoice webhooks delivery in the payments ledger"),
                          ("assistant", self.reply))
        self.brain.index()
        self.assertEqual(self.ask(), before)

    def test_never_borrow_an_answer_from_another_turn(self):
        tool = [{"type": "tool_use", "name": "Read", "input": {"path": self.query}}]
        self.conversation("trailing", ("user", self.query), ("assistant", self.reply), ("assistant", tool))
        self.conversation("unfinished", ("user", self.query), ("user", "Dark mode"),
                          ("assistant", "Choose an ivory foreground."))
        self.conversation("toolonly", ("user", "Try it now"), ("assistant", tool), ("assistant", self.reply))
        self.conversation("think", ("user", "Try it again"), ("assistant", [
            {"type": "thinking", "thinking": self.query}]), ("assistant", self.reply))
        self.conversation("notification", ("user", "<automated> " + self.query), ("assistant", self.reply))
        self.conversation("attachment", ("user", self.query + "\n## My request for Codex: dark mode"),
                          ("assistant", self.reply))
        self.conversation("noanswer", ("user", self.query), ("assistant", "OK"))
        self.conversation("echo", ("user", "Please handle " + self.query),
                          ("assistant", "Please handle " + self.query))
        self.brain.index()
        self.assertIsNone(self.ask())

    def test_distinct_endings_after_a_common_excerpt_still_disagree(self):
        for direction in ("allow", "reject"):
            self.conversation(direction, ("user", self.query), ("assistant", "padding " * 80 + direction))
        self.brain.index()
        self.assertIsNone(self.ask())

    def test_one_named_file_can_be_more_specific_than_ordinary_words(self):
        self.conversation("file", ("user", "Open ledger.py"), ("assistant", self.reply))
        self.brain.index()
        self.assertEqual(self.ask("ledger.py").session_id, "file")
        self.assertIsNone(self.ask("ledger"))

    def test_partial_match_needs_an_identifier_and_distinguishing_evidence(self):
        query = "ledger.py invoice webhooks delayed duplicates"
        self.conversation("one", ("user", "ledger.py invoice webhooks"), ("assistant", self.reply))
        self.brain.index()
        self.assertEqual(self.ask(query).matched, ("ledger.py", "invoice", "webhooks"))
        self.assertIsNone(self.ask(query + " retry_handler"))
        self.assertIsNone(self.ask(query + " latency overflow"))
        self.assertIsNone(self.ask("ledger invoice webhooks delayed duplicates"))
        self.conversation("two", ("user", "invoice totals in ledger.py"), ("assistant", self.reply))
        self.brain.index()
        self.assertIsNone(self.ask(query))
        self.assertEqual(self.ask(query, exclude=["two"]).session_id, "one")

    def test_overlapping_subtopics_suppress_a_close_partial_match(self):
        self.conversation("one", ("user", "invoice queue webhooks"), ("assistant", self.reply))
        self.conversation("two", ("user", "queue backlog"), ("assistant", self.reply))
        self.conversation("three", ("user", "invoice totals"), ("assistant", self.reply))
        self.conversation("four", ("user", "webhooks cleanup"), ("assistant", self.reply))
        self.brain.index()
        query = "delayed invoice queue webhooks"
        self.assertEqual(self.ask(query).session_id, "one")  # two-term lead
        self.conversation("five", ("user", "invoice queue"), ("assistant", self.reply))
        self.brain.index()
        self.assertIsNone(self.ask(query))
        self.assertEqual(self.ask("invoice queue webhooks").session_id, "one")

    def test_partial_completed_task_vetoes_transcript(self):
        query = "ledger.py invoice webhooks delayed duplicates"
        self.conversation("old", ("user", "ledger.py invoice webhooks"), ("assistant", self.reply))
        self.brain.index()
        self.assertIsInstance(self.ask(query), ReplyMatch)
        self.store.save("deliveries", goal="ledger.py invoice webhooks", progress="Shipped",
                        status="done", evidence="passed")
        self.assertIsNone(self.ask(query))

    def test_only_open_unique_checkpoint_from_another_session_no_index_needed(self):
        db = self.top / "missing.db"
        tasks = Checkpoints(self.top, db=db)
        self.assertIsNone(recall(self.query, path=self.top, db=db))
        self.assertFalse(tasks.path.exists())
        record = tasks.save("deliveries", goal=self.query, progress=self.reply,
                            status="blocked", source="pi:first", next_step="Await a test key.")
        found = recall(self.query, path=self.top, db=db)
        self.assertIsInstance(found, TaskMatch)
        self.assertEqual((found.task, found.revision, found.status), ("deliveries", 1, "blocked"))
        self.assertEqual(found.matched, ("invoice", "webhooks"))
        self.assertIn(record.next_step, found.text)
        self.assertIsNone(recall(self.query, path=self.top, db=db, exclude=["first"]))
        tasks.save("also", goal=self.query, progress="Competing work", next_step="Check.")
        self.assertIsNone(recall(self.query, path=self.top, db=db))
        self.assertFalse(db.exists())

    def test_drift_completion_or_self_match_cannot_resurrect_transcript(self):
        git(self.top, "init", "-q")
        commit = ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m"]
        git(self.top, *commit, "base")
        self.conversation("older")
        self.brain.index()
        self.assertIsInstance(self.ask(), ReplyMatch)
        self.store.save("ledger", progress="Stored IDs", goal=self.query, files=["ledger.py"],
                        source="codex:writer", next_step="Check replay")
        self.assertIsInstance(self.ask(), TaskMatch)
        self.assertIsNone(self.ask(exclude=["writer"]))
        file = self.top / "ledger.py"
        file.write_text("new")
        self.assertIsNone(self.ask())
        self.store.save("ledger", expect=1, progress="Tested", next_step="Review")
        self.assertEqual(self.ask().revision, 2)
        git(self.top, *commit, "changed")
        self.assertIsNone(self.ask())
        self.store.save("ledger", expect=2, progress="Released", status="done", evidence="Replay passed")
        self.assertIsNone(self.ask())
        self.assertEqual(self.store.resume("ledger").status, "done")

    def cli(self, *args):
        with redirect_stdout(io.StringIO()) as out:
            main(["--db", str(self.brain.path), "recall", self.query, "--path", str(self.top), *args])
        return out.getvalue()

    def test_full_replay_reference_for_both_kinds(self):
        self.conversation("one")
        self.brain.index()
        for kind in ("reply", "checkpoint"):
            with self.subTest(kind=kind):
                result = json.loads(self.cli("--json"))
                self.assertEqual(result["kind"], kind)
                self.assertEqual(result["matched"], ["invoice", "webhooks"])
                line = self.cli().splitlines()[-1]
                with redirect_stdout(io.StringIO()) as out:
                    main(shlex.split(line)[1:] + ["--json"])
                detail = json.loads(out.getvalue())
                if kind == "reply":
                    message, = detail["messages"]
                    self.assertEqual(message["text"], result["text"])
                    self.store.save("ledger", goal=self.query, progress="Saved", next_step="Replay")
                else:
                    self.assertEqual(detail["revision"], result["revision"])
                    self.assertEqual(detail["task"], result["task"])

    def test_excerpt_centers_late_evidence(self):
        self.conversation("long", ("user", "What is the outcome?"), ("assistant",
            "prefix " * 200 + self.query + " were rejected. " + "padding " * 200))
        self.brain.index()
        text = self.ask().text
        self.assertLessEqual(len(text), 320)
        self.assertIn("invoice webhooks were rejected", text)

    @settings(max_examples=25, deadline=None)
    @given(budget=st.integers(min_value=5, max_value=1600), as_json=st.booleans())
    def test_budget_measures_utf8_and_includes_newline(self, budget, as_json):
        if not self.brain.sessions():
            self.conversation("nonascii", ("user", self.query), ("assistant", "日本語 😊 " * 100))
            self.brain.index()
        flags = ["--json"] if as_json else []
        full = self.cli(*flags, "--max-bytes", "2000")
        self.assertIn("😊", full)
        actual = self.cli(*flags, "--max-bytes", str(budget))
        self.assertLessEqual(len(actual.encode("utf-8")), budget)
        self.assertEqual(actual, full if len(full.encode("utf-8")) <= budget else
                         ("null\n" if as_json else ""))
