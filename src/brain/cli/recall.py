"""The task-aware CLI. Emit a whole citation within the budget or nothing."""

import json
import shlex
from dataclasses import asdict

from brain import BrainError, ReplyMatch, TaskMatch, open_reference, recall

DEFAULT_BYTES = 1024


def register(sub) -> None:
    p = sub.add_parser("recall", help="one matching checkpoint or past reply in this project")
    p.add_argument("query", nargs="*", help="describe the current task or name a symbol")
    p.add_argument("--open", metavar="REF", help="recheck and open a current evidence reference")
    p.add_argument("--path", default=".", help="directory in the project (default: here)")
    p.add_argument("--exclude", action="append", default=[], metavar="SESSION")
    p.add_argument("--max-bytes", type=int, default=DEFAULT_BYTES, help="UTF-8 output budget (default 1024)")
    p.add_argument("--json", action="store_true", help="one object, or null if no evidence fits")
    p.set_defaults(func=run)


def reference(result: TaskMatch | ReplyMatch, path: str = ".", db=None) -> str:
    cmd = ["brain"]
    if db is not None:
        cmd += ["--db", str(db)]
    if isinstance(result, TaskMatch):
        cmd += ["resume", result.task, "--revision", str(result.revision)]
        if path != ".":
            cmd += ["--path", path]
    else:
        cmd += ["show", result.session_id, "--agent", result.agent, "--at", str(result.id),
                "-C", "0", "--no-tools"]
    return shlex.join(cmd)


def encode(result: TaskMatch | ReplyMatch) -> str:
    kind = "checkpoint" if isinstance(result, TaskMatch) else "reply"
    return json.dumps({"kind": kind, **asdict(result)}, ensure_ascii=False, separators=(",", ":"))


def run(args) -> None:
    if args.max_bytes < 5:
        raise BrainError("--max-bytes must be at least 5")
    if bool(args.query) == (args.open is not None):
        raise BrainError("give either a task description or --open REF")
    retrieve, query = (recall, " ".join(args.query)) if args.query else (open_reference, args.open)
    found = retrieve(query, path=args.path, db=args.db, exclude=args.exclude)
    empty = "null" if args.json else ""
    output = empty
    if found:
        if args.json:
            output = encode(found)
        else:
            label = f"{found.status} checkpoint" if isinstance(found, TaskMatch) else "past reply"
            quote = json.dumps(found.text, ensure_ascii=False)
            output = f"Unverified {label}\n{quote}\n{reference(found, args.path, args.db)}"
        if len(output.encode("utf-8")) + 1 > args.max_bytes:
            output = empty
    if output:
        print(output)
