"""State machines for a Copilot session, the index that follows it, and the hook that installs it.

Every protocol edge is checked on its own. Hypothesis then walks sequences of those edges, and
the same for installing and removing the hook: the index after any sequence is the messages of
every complete prefix that was indexed, a half-written line is not stored, and a hook file either
validates or is left untouched."""

import copy
import json
import os
import tempfile
import unittest
from argparse import Namespace
from io import StringIO
from pathlib import Path
from unittest import mock

from hypothesis import given, settings, strategies as st
from hypothesis.stateful import RuleBasedStateMachine, invariant, rule

from brain import Brain
from brain.cli import install
from brain.cli.install import CannotInstall, copilot_hooks, copilot_state
from brain.indexer import message_key
from brain.sources import _COPILOT_TOOLS, parse_copilot
from tests.copilot_fixtures import (EVENT, EVENTS, HOOK_FILE, HOOK_INPUT, HOOK_OUTPUT, IGNORED,
                                    TRANSITIONS, make, stamp)

FRESH = {None, "startup", "clear", "new"}
SURFACES = ("claude", "copilot", "vscode", "subagent", "pi", "sdk")
SOURCES = (None, "startup", "clear", "new", "resume", "compact", "other")
PAIRS = [(state, name) for state in TRANSITIONS for name in EVENTS]


def fold_keys(events: list[dict]) -> set[str]:
    token = _COPILOT_TOOLS.set({})
    try:
        keys, pos = set(), 0
        for event in events:
            raw = json.dumps(event).encode() + b"\n"
            for message in parse_copilot(event, pos).messages:
                keys.add(message_key(message))
            pos += len(raw)
        return keys
    finally:
        _COPILOT_TOOLS.reset(token)


def check_transition(state: str, name: str) -> None:
    """One edge of the session protocol, legal or not. The parser never raises; an ignored
    event stores nothing; a legal edge names a real next state."""
    legal = name in TRANSITIONS[state]
    if legal:
        if TRANSITIONS[state][name] not in TRANSITIONS:
            raise AssertionError(f"{state} --{name}--> {TRANSITIONS[state][name]}")
    event = make(name, 1)
    parsed = parse_copilot(event, 0)
    if name in IGNORED:
        if parsed.messages:
            raise AssertionError(name)
    if name == "session.start" and not parsed.meta.get("cwd"):
        raise AssertionError("session.start did not record the working directory")


class ProtocolTest(unittest.TestCase):
    def test_every_edge_is_defined_and_safe(self):
        self.assertEqual(len(PAIRS), len(TRANSITIONS) * len(EVENTS))
        for state, name in PAIRS:
            with self.subTest(state=state, event=name):
                check_transition(state, name)

    @settings(max_examples=40, deadline=None)
    @given(st.sampled_from(PAIRS))
    def test_hypothesis_replays_edges(self, pair):
        check_transition(*pair)


@settings(max_examples=12, stateful_step_count=8, deadline=None)
class CopilotIndexMachine(RuleBasedStateMachine):
    """Append, interrupt, rewrite, and index. The stored messages are exactly the union of what
    each indexed snapshot contained, because a rewrite does not delete what was stored before."""

    def __init__(self):
        super().__init__()
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.sid = "s1"
        self.path = self.root / "copilot" / "session-state" / self.sid / "events.jsonl"
        self.env = mock.patch.dict(os.environ, {
            "HOME": str(self.root / "home"),
            "CLAUDE_CONFIG_DIR": str(self.root / "claude"),
            "CODEX_HOME": str(self.root / "codex"),
            "PI_CODING_AGENT_DIR": str(self.root / "pi"),
            "COPILOT_HOME": str(self.root / "copilot"),
        })
        self.env.start()
        self.brain = Brain(self.root / "index.db")
        self.events: list[dict] = []
        self.seen: list[list[dict]] = []
        self.partial = b""
        self.phase = "new"
        self.n = 0
        self.noise_id: str | None = None
        self._mtime = 1_700_000_000_000_000_000

    def teardown(self):
        self.brain.close()
        self.env.stop()
        self.tmp.cleanup()

    def event(self, kind: str) -> dict:
        self.n += 1
        tool_id = f"noise-{self.n}" if kind == "tool.execution_complete" and self.noise_id else None
        rec = make(kind, self.n, tool_id=tool_id if kind == "tool.execution_complete" else None)
        if kind == "assistant.message":
            self.noise_id = f"noise-{self.n}"
        return rec

    def write_file(self) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        body = b"".join(json.dumps(event).encode() + b"\n" for event in self.events) + self.partial
        self.path.write_bytes(body)
        self._mtime += 1_000_000_000
        os.utime(self.path, ns=(self._mtime, self._mtime))

    @rule(name=st.sampled_from(EVENTS))
    def transition(self, name: str):
        if name not in TRANSITIONS[self.phase]:
            return  # not an edge from here; the edge list itself is checked exhaustively
        self.partial = b""
        self.events.append(self.event(name))
        self.phase = TRANSITIONS[self.phase][name]

    @rule()
    def finish_open_noise(self):
        if self.phase != "live" or not self.noise_id:
            return
        self.partial = b""
        self.n += 1
        # No toolName: the name has to come from the request indexed earlier.
        rec = {"type": "tool.execution_complete", "id": f"noise-result-{self.n}",
               "timestamp": stamp(self.n), "parentId": None,
               "data": {"toolCallId": self.noise_id, "success": True, "result": {"content": "done"}}}
        EVENT.validate(rec)
        self.events.append(rec)
        self.noise_id = None

    @rule(fragment=st.binary(min_size=1, max_size=24))
    def interrupt(self, fragment: bytes):
        if fragment.endswith(b"\n"):
            fragment = fragment[:-1] + b"x"
        self.partial = fragment

    @rule()
    def rewrite(self):
        self.partial = b""
        self.noise_id = None
        self.n += 1
        self.events = [make("session.start", self.n, cwd="/work/elsewhere")]
        self.phase = "live"

    @invariant()
    def index_matches_every_snapshot(self):
        self.write_file()
        self.brain.index()
        self.seen.append(copy.deepcopy(self.events))
        keys: set[str] = set()
        cwd = title = None
        for snap in self.seen:
            keys |= fold_keys(snap)
            snap_title = None
            for event in snap:
                data = event.get("data") or {}
                if event.get("type") in ("session.start", "session.resume") and cwd is None:
                    found = (data.get("context") or {}).get("cwd")
                    if isinstance(found, str) and found:
                        cwd = found
                raw = data.get("customTitle")
                if event.get("type") in ("session.start", "session.resume") and isinstance(raw, str) \
                        and raw.strip():
                    snap_title = raw.strip()
            if snap_title:
                title = snap_title
        stored = {row[0] for row in self.brain.db.execute(
            "SELECT source_id FROM messages WHERE agent = 'copilot' AND session_id = ?", (self.sid,))}
        assert stored == keys
        row = self.brain.db.execute(
            "SELECT cwd, custom_title FROM sessions WHERE agent = 'copilot' AND session_id = ?",
            (self.sid,)).fetchone()
        assert row is not None
        assert row["cwd"] == cwd and row["custom_title"] == title
        again = self.brain.index()
        assert again.messages == 0 and again.files == 0


TestCopilotIndex = CopilotIndexMachine.TestCase


@settings(max_examples=15, stateful_step_count=10, deadline=None)
class HookMachine(RuleBasedStateMachine):
    """Install and remove the Copilot hook, including a foreign hook and a file we cannot read.
    After every step the file validates, foreign hooks are still there, and the state word agrees
    with the command Copilot would run."""

    def __init__(self):
        super().__init__()
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name)
        self.env = mock.patch.dict(os.environ, {"HOME": str(self.home), "COPILOT_HOME": ""})
        self.env.start()
        self.commands = {
            "A": "/opt/brain-a/bin/brain brief --hook",
            "B": "/opt/brain-b/bin/brain brief --hook",
        }
        self.installed: str | None = None
        self.others: list[str] = []
        self.corrupt = False
        self.corrupt_bytes = b""

    def teardown(self):
        self.env.stop()
        self.tmp.cleanup()

    @rule(which=st.sampled_from(("A", "B")))
    def install(self, which: str):
        command = self.commands[which]
        path = copilot_hooks()
        if self.corrupt:
            before = path.read_bytes()
            try:
                install.set_copilot_hook(path, command)
            except CannotInstall:
                assert path.read_bytes() == before
                return
            raise AssertionError("a version 2 hook file was modified")
        result = install.set_copilot_hook(path, command)
        if self.installed == command:
            assert result == "kept"
        elif self.installed:
            assert result == "updated"
        else:
            assert result == "added"
        self.installed = command

    @rule()
    def uninstall(self):
        path = copilot_hooks()
        if self.corrupt:
            before = path.read_bytes()
            try:
                install.remove_copilot_hook(path)
            except CannotInstall:
                assert path.read_bytes() == before
                return
            raise AssertionError("a version 2 hook file was removed")
        removed = install.remove_copilot_hook(path)
        assert removed is (self.installed is not None)
        self.installed = None

    @rule()
    def insert_other(self):
        if self.corrupt:
            return
        path = copilot_hooks()
        data = json.loads(path.read_text()) if path.exists() else {"version": 1, "hooks": {}}
        data.setdefault("hooks", {}).setdefault("sessionStart", []).append(
            {"type": "command", "bash": f"echo other-{len(self.others)}", "timeoutSec": 1})
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(data, indent=2) + "\n")
        self.others.append(f"echo other-{len(self.others)}")

    @rule()
    def corrupt(self):
        path = copilot_hooks()
        path.parent.mkdir(parents=True, exist_ok=True)
        self.corrupt_bytes = b'{"version": 2, "hooks": {}}\n'
        path.write_bytes(self.corrupt_bytes)
        self.corrupt = True

    @invariant()
    def file_and_state_agree(self):
        path = copilot_hooks()
        if self.corrupt:
            assert path.read_bytes() == self.corrupt_bytes
            assert copilot_state(path, self.commands["A"]) == "stale"
            return
        if path.exists():
            data = json.loads(path.read_text())
            if data.get("version") == 1:
                HOOK_FILE.validate(data)
            commands = [hook.get("bash") for entry in (data.get("hooks") or {}).get("sessionStart") or []
                        if isinstance(entry, dict) for hook in [entry]]
            for other in self.others:
                assert other in commands
        if self.installed:
            assert copilot_state(path, self.installed) == "installed"
            for other in self.commands.values():
                if other != self.installed:
                    assert copilot_state(path, other) == "stale"
        else:
            assert copilot_state(path, self.commands["A"]) == "missing"


TestCopilotHook = HookMachine.TestCase


class HookTransitionTest(unittest.TestCase):
    """The install/remove edges that the machine composes, each built on its own."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)
        self.env = mock.patch.dict(os.environ, {"HOME": str(self.home), "COPILOT_HOME": ""})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.command = "/opt/brain-a/bin/brain brief --hook"
        self.other = "/opt/brain-b/bin/brain brief --hook"

    def path(self) -> Path:
        return copilot_hooks()

    def put(self, data: dict | None) -> None:
        path = self.path()
        if data is None:
            if path.exists():
                path.unlink()
            return
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(data, indent=2) + "\n")

    def entry(self, command: str) -> dict:
        return {"type": "command", "bash": command, "timeoutSec": 5}

    def test_each_install_and_remove_edge(self):
        ours = self.entry(self.command)
        stale = self.entry(self.other)
        foreign = {"type": "command", "bash": "echo hi", "timeoutSec": 1}
        cases = {
            "absent": None,
            "ours": {"version": 1, "hooks": {"sessionStart": [ours]}},
            "stale": {"version": 1, "hooks": {"sessionStart": [stale]}},
            "foreign": {"version": 1, "hooks": {"sessionStart": [foreign]}},
            "both": {"version": 1, "hooks": {"sessionStart": [foreign, ours],
                                             "sessionEnd": [foreign]}},
            "missing-version": {"hooks": {"sessionStart": [ours]}},
            "bash-hides-command": {"version": 1, "hooks": {"sessionStart": [
                {"type": "command", "bash": "echo hi", "command": self.command, "timeoutSec": 1}]}},
        }
        expect_install = {
            "absent": "added", "ours": "kept", "stale": "updated", "foreign": "added",
            "both": "kept", "missing-version": "kept", "bash-hides-command": "added",
        }
        for name, data in cases.items():
            with self.subTest(edge=name):
                self.put(data)
                before = self.path().read_bytes() if data is not None else None
                result = install.set_copilot_hook(self.path(), self.command)
                self.assertEqual(result, expect_install[name])
                if result == "kept":
                    self.assertEqual(self.path().read_bytes(), before)
                else:
                    HOOK_FILE.validate(json.loads(self.path().read_text()))
                self.assertEqual(copilot_state(self.path(), self.command), "installed")
                if name == "bash-hides-command":
                    hooks = json.loads(self.path().read_text())["hooks"]["sessionStart"]
                    self.assertEqual(hooks[0]["bash"], "echo hi")
                if name == "both":
                    self.assertIn("sessionEnd", json.loads(self.path().read_text())["hooks"])

        for name, data in cases.items():
            with self.subTest(edge=f"remove {name}"):
                self.put(data)
                if name == "bash-hides-command":
                    # The command Unix runs is `echo hi`, so there is nothing of ours to remove.
                    self.assertFalse(install.remove_copilot_hook(self.path()))
                    self.assertEqual(json.loads(self.path().read_text()), data)
                    continue
                removed = install.remove_copilot_hook(self.path())
                self.assertEqual(removed, name in {"ours", "stale", "both", "missing-version"})
                self.assertEqual(copilot_state(self.path(), self.command), "missing")
                if name == "both":
                    left = json.loads(self.path().read_text())
                    self.assertEqual(left["hooks"]["sessionStart"], [foreign])
                    self.assertEqual(left["hooks"]["sessionEnd"], [foreign])
                if name in {"ours", "stale", "missing-version"}:
                    self.assertFalse(self.path().exists())

    def test_a_file_of_the_wrong_version_is_untouched(self):
        path = self.path()
        path.parent.mkdir(parents=True)
        original = b'{"version": 2, "hooks": {"sessionStart": []}}\n'
        path.write_bytes(original)
        for action in (lambda: install.set_copilot_hook(path, self.command),
                       lambda: install.remove_copilot_hook(path)):
            with self.assertRaises(CannotInstall):
                action()
            self.assertEqual(path.read_bytes(), original)
        self.assertEqual(copilot_state(path, self.command), "stale")


class HookBriefTest(unittest.TestCase):
    """What `brain brief --hook` prints for every surface and every session source."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name) / "proj"
        (self.root / ".git").mkdir(parents=True)
        handover = self.root / ".agents" / "brain" / "old.md"
        handover.parent.mkdir(parents=True)
        handover.write_text("finished\n")
        self.db = Path(self.tmp.name) / "missing.db"

    def invoke(self, surface: str, source: str | None, extra: dict | None = None) -> str:
        event = {"cwd": str(self.root), "session_id": "current"}
        if source is not None:
            event["source"] = source
        if surface == "copilot":
            event["sessionId"] = "current"
        elif surface == "vscode":
            event["hook_event_name"] = "SessionStart"
        elif surface == "subagent":
            event["agentId"] = "child"
        for key, value in (extra or {}).items():
            event.setdefault(key, value)
        names = ("PI_CODING_AGENT", "CLAUDE_CODE_ENTRYPOINT")
        saved = {key: os.environ.get(key) for key in names}
        os.environ.pop("PI_CODING_AGENT", None)
        os.environ.pop("CLAUDE_CODE_ENTRYPOINT", None)
        if surface == "pi":
            os.environ["PI_CODING_AGENT"] = "1"
        elif surface == "sdk":
            os.environ["CLAUDE_CODE_ENTRYPOINT"] = "sdk-cli"
        out = StringIO()
        args = Namespace(db=self.db, limit=3, exclude=[])
        try:
            with mock.patch("sys.stdin", StringIO(json.dumps(event))), mock.patch("sys.stdout", out):
                from brain.cli import hook_brief
                hook_brief(args)
        finally:
            for key, value in saved.items():
                if value is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = value
        return out.getvalue()

    def expect(self, surface: str, source: str | None) -> str:
        if surface in {"pi", "sdk", "subagent"} or source not in FRESH:
            return "empty"
        return "json" if surface in {"copilot", "vscode"} else "text"

    def classify(self, raw: str, surface: str, source: str | None) -> str:
        text = raw.strip()
        if not text:
            return "empty"
        if text.startswith("{"):
            data = json.loads(text)
            HOOK_OUTPUT.validate(data)
            self.assertIn("Handover from an earlier session", data["additionalContext"])
            if source is not None:
                HOOK_INPUT.validate({"cwd": str(self.root), "source": source,
                                     **({"sessionId": "current"} if surface == "copilot" else {}),
                                     **({"hook_event_name": "SessionStart"} if surface == "vscode" else {})})
            return "json"
        self.assertIn("Handover from an earlier session", text)
        return "text"

    def test_every_surface_and_source(self):
        self.assertEqual(len(SURFACES) * len(SOURCES), 42)
        for surface in SURFACES:
            for source in SOURCES:
                with self.subTest(surface=surface, source=source):
                    kind = self.classify(self.invoke(surface, source), surface, source)
                    self.assertEqual(kind, self.expect(surface, source), (surface, source))

    @settings(max_examples=30, deadline=None)
    @given(st.sampled_from(SURFACES), st.sampled_from(SOURCES),
           st.dictionaries(st.from_regex(r"extra[a-z]{0,6}", fullmatch=True),
                           st.text(max_size=12), max_size=3))
    def test_hypothesis_extra_fields_do_not_change_the_edge(self, surface, source, extra):
        kind = self.classify(self.invoke(surface, source, extra), surface, source)
        self.assertEqual(kind, self.expect(surface, source))

    def test_garbage_on_stdin_prints_nothing(self):
        out = StringIO()
        args = Namespace(db=self.db, limit=3, exclude=[])
        with mock.patch("sys.stdin", StringIO("not json")), mock.patch("sys.stdout", out):
            from brain.cli import hook_brief
            hook_brief(args)
        self.assertEqual(out.getvalue(), "")


class DiscoveryTest(unittest.TestCase):
    @settings(max_examples=25, deadline=None)
    @given(st.lists(st.tuples(st.sampled_from(("dir", "flat", "both")),
                              st.from_regex(r"[a-z0-9]{4,8}", fullmatch=True)),
                    min_size=0, max_size=8, unique_by=lambda item: item[1]))
    def test_each_session_is_found_once_and_the_directory_wins(self, sessions):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "session-state"
            root.mkdir()
            expect = {}
            for layout, sid in sessions:
                if layout in {"dir", "both"}:
                    path = root / sid / "events.jsonl"
                    path.parent.mkdir()
                    path.write_text("{}\n")
                    expect[sid] = path
                if layout in {"flat", "both"}:
                    path = root / f"{sid}.jsonl"
                    path.write_text("{}\n")
                    expect.setdefault(sid, path)
            with mock.patch.dict(os.environ, {"COPILOT_HOME": tmp}):
                from brain.sources import copilot_sources
                found = {src.session_id: src.path for src in copilot_sources()}
            self.assertEqual(found, expect)


if __name__ == "__main__":
    unittest.main()
