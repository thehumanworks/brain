"""JSON Schema for Copilot events and for the hook brain installs.

Valid events are the ones the session protocol emits. The parser accepts every one of them,
drops what is not part of the conversation, and the byte filter still sees every event it has
to read. Documents outside the schema are rejected."""

import json
import unittest

from hypothesis import given, settings, strategies as st
from jsonschema import ValidationError

from brain.cli.install import copilot_entry, copilot_snippet
from brain.sources import WANTED, _COPILOT_TOOLS, parse_copilot
from tests.copilot_fixtures import (EVENT, EVENTS, HOOK_ENTRY, HOOK_FILE, HOOK_OUTPUT, IGNORED,
                                    OPAQUE, TRANSFORMED, make)

MUST_SEE = set(EVENTS) - {"assistant.turn_start", "assistant.turn_end", "session.shutdown"}


class SchemaTest(unittest.TestCase):
    def test_one_of_each_event_and_the_hook_we_write(self):
        for n, kind in enumerate(EVENTS):
            EVENT.validate(make(kind, n))
        entry = copilot_entry("/opt/brain/bin/brain brief --hook")
        HOOK_ENTRY.validate(entry)
        HOOK_FILE.validate(json.loads(copilot_snippet("/opt/brain/bin/brain brief --hook")))
        HOOK_OUTPUT.validate({"additionalContext": "Earlier sessions in ~/work."})

    def test_documents_outside_the_schema_are_rejected(self):
        rejected = [
            {},
            {"type": "user.message"},
            {"type": "user.message", "id": "e", "timestamp": "yesterday", "parentId": None,
             "data": {"content": "hi"}},
            {"type": "user.message", "id": "e", "timestamp": "2026-10-28T10:00:00Z",
             "parentId": None, "data": []},
            {"type": "user.message", "id": "e", "timestamp": "2026-10-28T10:00:00Z",
             "parentId": None, "data": {}},
            {"type": "nope", "id": "e", "timestamp": "2026-10-28T10:00:00Z", "parentId": None,
             "data": {}},
            {"version": 2, "hooks": {}},
            {"version": 1, "hooks": {"sessionStart": [{"type": "command"}]}},
            {"additionalContext": ""},
            {"additionalContext": "hi", "extra": True},
        ]
        for document in rejected:
            with self.subTest(document=document):
                accepted = []
                for check in (EVENT.validate, HOOK_FILE.validate, HOOK_OUTPUT.validate):
                    try:
                        check(document)
                    except ValidationError:
                        continue
                    accepted.append(check.__name__ if hasattr(check, "__name__") else "schema")
                self.assertEqual(accepted, [], document)

    @settings(max_examples=60, deadline=None)
    @given(st.sampled_from(EVENTS), st.integers(min_value=0, max_value=10_000))
    def test_every_schema_valid_event_parses_and_stays_visible(self, kind, n):
        event = make(kind, n)
        EVENT.validate(event)
        token = _COPILOT_TOOLS.set({})
        try:
            parsed = parse_copilot(event, n)
        finally:
            _COPILOT_TOOLS.reset(token)
        texts = [message.text for message in parsed.messages]
        self.assertTrue(all(OPAQUE not in text and TRANSFORMED not in text for text in texts))
        self.assertTrue(all(message.role in {"user", "assistant", "tool", "system"}
                            and message.kind in {"text", "thinking", "tool_call", "tool_result",
                                                  "summary", "context"}
                            for message in parsed.messages))
        if kind in IGNORED:
            self.assertEqual(parsed.messages, [])
        if kind == "assistant.message":
            self.assertTrue(any(text.startswith("bash\n") for text in texts))
            self.assertFalse(any(text.startswith("report_intent") for text in texts))
        if kind == "user.message":
            self.assertIn("prompt", texts[0])
            self.assertIn(f"/work/app/note-{n}.txt", texts[1])
        raw = json.dumps(event).encode()
        spaced = json.dumps(event, indent=2).encode()
        if kind in MUST_SEE:
            self.assertTrue(any(needle in raw and needle in spaced for needle in WANTED["copilot"]))

    def test_a_noise_result_is_dropped_once_its_request_was_seen(self):
        token = _COPILOT_TOOLS.set({})
        try:
            parse_copilot(make("assistant.message", 3), 0)
            noise = parse_copilot(make("tool.execution_complete", 4, tool_id="noise-3"), 0)
            real = parse_copilot(make("tool.execution_complete", 5, tool_id="call-3"), 0)
        finally:
            _COPILOT_TOOLS.reset(token)
        self.assertEqual(noise.messages, [])
        self.assertEqual([message.text for message in real.messages], ["output 5"])

    def test_detailed_content_wins_and_an_empty_one_does_not_hide_contents(self):
        full = parse_copilot(make("tool.execution_complete", 1), 0)
        self.assertEqual(full.messages[0].text, "output 1")
        self.assertNotIn("short", full.messages[0].text)


if __name__ == "__main__":
    unittest.main()
