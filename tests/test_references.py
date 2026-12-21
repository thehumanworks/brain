"""Short-lived evidence choices. A stale lookup can only abstain, never select new work."""

import io
import json
import re
import unittest
from contextlib import redirect_stdout
from dataclasses import replace

from hypothesis import given, strategies as st

from brain import Brain, Checkpoints, open_reference, recall
from brain.cli import main
from brain.retrieval import _passage
from test_brain import Fixture, claude, jsonl


class PassageTest(unittest.TestCase):
    @given(st.lists(st.sampled_from(["API", "a-a-a", "Straße", "strasse", "index", "reindex",
                                     "db.py", "src/db.py", "pre", "🔥", "db", "出力"]),
                    min_size=1, max_size=20), st.integers(1, 40))
    def test_passage_maximizes_whole_term_coverage_against_every_possible_slice(self, parts, width):
        text = " ".join(parts)
        terms = {"api", "a-a", "strasse", "index", "db.py", "src/db.py", "db", "出力"}
        identifiers = {"db.py", "src/db.py"}
        # Independent oracle with boundaries checked on the full, original string.
        spans = [(start, end, part.casefold())
                 for start in range(len(text))
                 if not start or not re.match(r"\w", text[start - 1])
                 for end in range(start + 1, min(len(text), start + 10) + 1)
                 if end == len(text) or not re.match(r"\w", text[end])
                 if (part := text[start:end]).casefold() in terms]

        def score(left):
            found = {t for a, b, t in spans if left <= a and b <= left + width}
            return len(found & identifiers), len(found)

        left = _passage(text, {t: t in identifiers for t in terms}, width)
        choices = range(max(1, len(text) - width + 1))
        self.assertIn(left, choices)
        self.assertEqual(score(left), max(map(score, choices)))


class ReferenceTest(Fixture):
    def setUp(self):
        super().setUp()
        self.top = self.root.resolve()
        self.store = Checkpoints(self.top, db=self.brain.path)
        self.query = "invoice webhooks"

    def ask(self):
        return recall(self.query, path=self.top, db=self.brain.path)

    def open(self, ref, **kwargs):
        return open_reference(ref, path=self.top, db=self.brain.path, **kwargs)

    def cli(self, *args):
        with redirect_stdout(io.StringIO()) as buf:
            main(["--db", str(self.brain.path), "recall", "--path", str(self.top), "--json", *args])
        return buf.getvalue()

    def write_turn(self, text):
        self.write("claude/projects/x/earlier.jsonl", jsonl(
            claude("u", "user", "What is the result?", cwd=str(self.top)),
            claude("a", "assistant", text, cwd=str(self.top))))

    def test_long_answer_reopens_at_the_cited_excerpt_in_the_default_budget(self):
        self.write_turn("prefix " * 8000 + "invoice webhooks use delivery_id" + " padding" * 500)
        self.brain.index()
        selected = self.ask()
        self.assertIn("delivery_id", selected.text)
        self.assertEqual(self.open(selected.ref), replace(selected, matched=()))
        result = self.cli("--open", selected.ref)
        self.assertLessEqual(len(result.encode()), 1024)
        self.assertEqual(json.loads(result)["text"], selected.text)
        self.assertEqual(self.cli("--open", selected.ref, "--max-bytes", "5"), "null\n")
        self.assertIsNone(self.open(selected.ref, exclude=["earlier"]))
        other = self.top / "unrelated"
        other.mkdir()
        self.assertIsNone(open_reference(selected.ref, path=other, db=self.brain.path))

    def test_filename_and_dense_evidence_beat_repeated_generic_terms(self):
        self.query = "invoice webhooks ledger.py"
        self.write_turn("invoice " * 90 + "webhooks " * 90 + "noise " * 100 +
                        "A change to ledger.py fixed invoice webhooks. Replay passed." + " end" * 200)
        self.brain.index()
        picked = self.ask()
        self.assertIn("ledger.py fixed invoice webhooks. Replay passed.", picked.text)
        self.assertLessEqual(len(picked.text), 320)
        self.assertEqual(self.open(picked.ref).text, picked.text)

    def test_complete_identifiers_take_priority_and_old_references_keep_their_position(self):
        self.query = "invoice webhooks ledger.py"
        self.write_turn("invoice webhooks " + "more " * 100 + "Change ledger.py here.")
        self.brain.index()
        picked = self.ask()
        self.assertIn("ledger.py", picked.text)
        self.query = "invoice webhooks"
        other = self.ask()
        self.assertIn("invoice webhooks", other.text)
        self.assertNotEqual(other.ref, picked.ref)
        self.assertEqual(self.open(other.ref).text, other.text)
        self.assertEqual(self.open(picked.ref).text, picked.text)

    def test_same_numeric_id_after_rebuild_can_never_substitute_new_text(self):
        self.write_turn("invoice webhooks were disabled.")
        self.brain.index()
        selected = self.ask()
        self.write_turn("invoice webhooks were enabled.")
        with Brain(self.top / "rebuilt.db") as rebuilt:
            rebuilt.index()
            new = recall(self.query, path=self.top, db=rebuilt.path)
            self.assertEqual((new.agent, new.session_id, new.id), (selected.agent, selected.session_id, selected.id))
            self.assertNotEqual(new.ref, selected.ref)
            self.assertIsNone(open_reference(selected.ref, path=self.top, db=rebuilt.path))

    def test_tool_after_reply_invalidates_the_reference(self):
        self.write_turn("invoice webhooks were disabled.")
        self.brain.index()
        selected = self.ask()
        self.write("claude/projects/x/earlier.jsonl", jsonl(
            claude("tool", "assistant", [{"type": "tool_use", "name": "Edit", "input": {}}],
                   cwd=str(self.top))), append=True)
        self.brain.index()
        self.assertIsNone(self.open(selected.ref))
        self.assertTrue(self.hits(self.query))

    def test_updated_closed_or_modified_work_rejects_an_old_pointer(self):
        self.store.save("payment", goal=self.query, progress="Stored delivery ID",
                        next_step="Replay", files=["billing.py"], source="pi:first")
        initial = self.ask()
        self.assertEqual(self.open(initial.ref), replace(initial, matched=()))
        self.assertIsNone(self.open(initial.ref, exclude=["first"]))
        (self.top / "billing.py").write_text("changed")
        self.assertIsNone(self.open(initial.ref))
        self.store.save("payment", expect=1, progress="Replay OK", next_step="Review")
        self.assertIsNone(self.open(initial.ref))
        newer = self.ask()
        self.assertIsNotNone(self.open(newer.ref))
        self.store.save("payment", expect=2, status="done", progress="Closed", evidence="passed")
        self.assertEqual(self.cli("--open", newer.ref), "null\n")
        self.assertEqual(self.store.resume("payment", revision=1).next_step, "Replay")

    def test_invalid_ref_never_falls_back_to_a_fresh_selection(self):
        self.write_turn("invoice webhooks were disabled.")
        self.brain.index()
        ref = self.ask().ref
        for value in (ref + ".", "r.9999999999999999999.0." + "a" * 24, "", self.query,
                      ref[:-1] + ("a" if ref[-1] != "a" else "b"), ref.replace(".0.", ".1.")):
            self.assertEqual(self.cli("--open", value), "null\n")
        with self.assertRaisesRegex(SystemExit, "either"):
            self.cli(self.query, "--open", ref)

    def test_direct_request_uses_the_exact_task_even_if_its_name_is_a_stop_word(self):
        for name in ("drafts", "fix", "A", "delivery-retries", "Delivery-Retries"):
            self.store.save(name, goal="invoice webhooks", progress="Stored delivery key",
                            next_step="Test replay", source="pi:old")
        for request in ("Resume task drafts", "please continue task `fix`", "brain resume A",
                        "continue task delivery-retries", "resume task Delivery-Retries"):
            self.query = request
            name = request.split()[-1].strip("`")
            self.assertEqual(self.ask().task, name)
            self.assertEqual(self.ask().matched, (name,))
            self.assertIsNone(recall(request, path=self.top, db=self.brain.path, exclude=["old"]))
        self.query = "continue"
        self.assertIsNone(self.ask())
        self.store.save("drafts", expect=1, progress="Retested", next_step="Verify")
        draft, = self.store.latest(task="drafts")
        self.assertEqual(draft.revision, 2)
        self.assertEqual(self.store.latest(task="draft"), [])
        self.query = "resume task drafts"
        self.assertEqual(self.ask().revision, 2)

    def test_missing_closed_or_drifted_name_never_searches_transcripts(self):
        self.write_turn("The payments.py handler uses delivery IDs.")
        self.brain.index()
        self.query = "resume task payments.py"
        self.assertIsNone(self.ask())
        self.store.save("payments.py", goal="Reconcile invoices", progress="Stored",
                        next_step="Verify", files=["ledger"])
        ref = self.ask().ref
        (self.top / "ledger").touch()
        self.assertIsNone(self.ask())
        self.assertIsNone(self.open(ref))
        self.store.save("payments.py", expect=1, progress="Done", status="done", evidence="Checked")
        self.assertIsNone(self.ask())
        self.query = "resume task Payments.py"
        self.assertIsNone(self.ask())

    def test_absent_project_cannot_supply_an_automatic_handoff(self):
        project = self.top / "vanishing"
        project.mkdir()
        store = Checkpoints(project, db=self.brain.path)
        store.save("short", goal=self.query, progress="Stored", next_step="Check")
        options = dict(path=project, db=self.brain.path)
        ref = recall(self.query, **options).ref
        project.rename(self.top / "moved")
        self.assertIsNone(recall("continue task short", **options))
        self.assertIsNone(recall(self.query, **options))
        self.assertIsNone(open_reference(ref, **options))
