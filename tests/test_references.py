"""Short-lived evidence choices. A stale lookup can only abstain, never select new work."""

import io
import json
from contextlib import redirect_stdout
from dataclasses import replace

from brain import Brain, Checkpoints, open_reference, recall
from brain.cli import main
from test_brain import Fixture, claude, jsonl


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
