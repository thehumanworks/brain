"""Schema-valid Copilot events and the session protocol, shared by the schema and state tests."""

import json
from pathlib import Path

from jsonschema import Draft202012Validator

ROOT = json.loads((Path(__file__).parent / "schemas" / "copilot.schema.json").read_text())
_DEFS = {"$defs": ROOT["$defs"]}


def validator(name: str) -> Draft202012Validator:
    schema = {**_DEFS, "$ref": f"#/$defs/{name}"}
    return Draft202012Validator(schema)


EVENT = validator("event")
HOOK_FILE = validator("hookFile")
HOOK_ENTRY = validator("hookEntry")
HOOK_INPUT = validator("hookInput")
HOOK_OUTPUT = validator("hookOutput")

OPAQUE = "opaque-secret-value"
TRANSFORMED = "transformed-secret-value"

# Every event the protocol can emit. `tool.execution_start` is read for the tool's name and
# then dropped; the turn markers and `session.shutdown` are ignored outright.
LIVE = {
    "user.message": "live",
    "assistant.reasoning": "live",
    "assistant.message": "live",
    "tool.execution_start": "live",
    "tool.execution_complete": "live",
    "tool.execution_end": "live",
    "system.message": "live",
    "session.resume": "live",
    "assistant.turn_start": "live",
    "assistant.turn_end": "live",
    "session.shutdown": "closed",
}
TRANSITIONS = {
    "new": {"session.start": "live"},
    "live": LIVE,
    "closed": {"session.resume": "live", "session.start": "live"},
}
EVENTS = tuple(sorted({name for edges in TRANSITIONS.values() for name in edges}))
IGNORED = {"assistant.turn_start", "assistant.turn_end", "session.shutdown", "tool.execution_start"}


def stamp(n: int) -> str:
    n = n % 86400
    return f"2026-10-28T{n // 3600:02d}:{(n // 60) % 60:02d}:{n % 60:02d}Z"


def make(kind: str, n: int, *, cwd: str = "/work/app", text: str | None = None,
         tool_id: str | None = None) -> dict:
    """One schema-valid event. `n` keeps ids and timestamps unique across a session."""
    if kind == "session.start":
        data = {"sessionId": "s1", "copilotVersion": "1.0.80", "context": {"cwd": cwd},
                "customTitle": f"Title {n}"}
    elif kind == "session.resume":
        data = {"context": {"cwd": cwd}, "eventCount": n}
    elif kind == "user.message":
        data = {"content": f"prompt {n}" if text is None else text,
                "transformedContent": TRANSFORMED, "attachments": [{"path": f"{cwd}/note-{n}.txt"}]}
    elif kind == "assistant.reasoning":
        data = {"content": f"thinking {n}", "reasoningId": f"r{n}"}
    elif kind == "assistant.message":
        data = {
            "content": f"reply {n}",
            "reasoningText": f"note {n}",
            "reasoningOpaque": OPAQUE,
            "toolRequests": [
                {"toolCallId": f"noise-{n}", "name": "report_intent",
                 "arguments": {"intent": "status"}, "type": "function"},
                {"toolCallId": f"call-{n}", "name": "bash",
                 "arguments": {"command": f"echo {n}"}, "type": "function"},
            ],
        }
    elif kind == "tool.execution_start":
        data = {"toolCallId": tool_id or f"call-{n}", "toolName": "bash",
                "arguments": {"command": f"echo {n}"}}
    elif kind == "tool.execution_complete":
        data = {"toolCallId": tool_id or f"call-{n}", "success": True,
                "result": {"content": "short", "detailedContent": f"output {n}"}}
    elif kind == "tool.execution_end":
        data = {"toolCallId": tool_id or f"call-{n}", "success": False,
                "error": {"message": f"failed {n}"}}
    elif kind == "system.message":
        data = {"content": f"context {n}"}
    elif kind in ("assistant.turn_start", "assistant.turn_end", "session.shutdown"):
        data = {"turnId": str(n)}
    else:
        raise AssertionError(kind)
    rec = {"type": kind, "id": f"{kind}-{n}", "timestamp": stamp(n), "parentId": None, "data": data}
    EVENT.validate(rec)
    return rec
