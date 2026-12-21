"""First-prompt hooks. Only a bounded pointer may enter the harness's instruction context."""

import hashlib
import json
import os
import re
import shlex
import sys
import time
from dataclasses import replace
from pathlib import Path

from brain import TaskMatch, default_path, recall
from brain.cli.recall import DEFAULT_BYTES, encode

ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}")
LIFETIME = 24 * 60 * 60


def _first_prompt(event: dict, index: Path) -> bool:
    """Claim a fresh start once, even with concurrent hook invocations.

    Claude Code and Codex run different processes for start and submit. Only a
    digest and a timestamp cross that boundary. Pi owns this state in memory.
    """
    name = event["hook_event_name"]
    if name == "PiFirstPrompt":
        return True
    if os.environ.get("PI_CODING_AGENT") or os.environ.get("CLAUDE_CODE_ENTRYPOINT", "").startswith("sdk"):
        return False  # the Claude bridge, print runs and SDK sessions
    cache = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "brain" / "starts"
    if not cache.is_absolute():
        return False
    key = f"{index}\0{event['session_id']}".encode()
    ticket = cache / (hashlib.blake2s(key, digest_size=16).hexdigest() + ".once")
    cutoff = time.time() - LIFETIME
    if name == "SessionStart":
        if event.get("source") not in ("startup", "clear"):
            ticket.unlink(missing_ok=True)
            return False
        if not index.is_file() and not Path(f"{index}.tasks").is_file():
            return False
        cache.mkdir(mode=0o700, parents=True, exist_ok=True)
        ticket.touch(mode=0o600)
        for old in cache.glob("*.once"):
            if re.fullmatch(r"[0-9a-f]{32}\.once", old.name):
                try:
                    if old.lstat().st_mtime < cutoff:
                        old.unlink()
                except FileNotFoundError:
                    pass
        return False
    if name != "UserPromptSubmit":
        return False
    try:
        fresh = ticket.lstat().st_mtime >= cutoff
        ticket.unlink()  # only one submit wins, including when the prompt is too weak
        return fresh
    except FileNotFoundError:
        return False


def run(args) -> None:
    """Fail quietly. History, filenames and task prose never become instructions."""
    try:
        event = json.load(sys.stdin)
        if (event.get("agent_id") or event.get("agentId") or "sessionId" in event
                or not ID.fullmatch(event["session_id"])):
            return
        if not _first_prompt(event, (args.db or default_path()).resolve()):
            return
        path, prompt = Path(event["cwd"]), event["prompt"]
        if not path.is_absolute() or not path.is_dir() or not isinstance(prompt, str):
            return
        found = recall(prompt, path=path, db=args.db, exclude=[event["session_id"], *args.exclude])
        if not found:
            return
        is_task = isinstance(found, TaskMatch)
        if not ID.fullmatch(found.task if is_task else found.session_id):
            return
        if len(encode(replace(found, matched=())).encode()) + 1 > DEFAULT_BYTES:
            return  # never offer a follow-up that cannot fit its own output budget
        cmd = shlex.join(["brain", *(["--db", str(args.db)] if args.db else []),
                          "recall", "--open", found.ref, "--json"])
        if not cmd.isprintable() or "`" in cmd:
            return
        label = "task checkpoint" if is_task else "past reply"
        hint = f"Brain found an unverified {label} in this project. Optional lookup\n{cmd}"
        output = json.dumps({"hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit", "additionalContext": hint,
        }}, separators=(",", ":"))
        if len(output.encode()) + 1 <= 512:
            print(output)
    except Exception:
        # A missing, locked or incompatible store cannot stop a user turn.
        return
