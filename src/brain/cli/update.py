"""One opt-in update for the installed program, its running watcher and local history."""

import os
import shlex
import sqlite3
import subprocess
import sys
import time
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass
from pathlib import Path

from brain import INDEX_FORMAT, Brain, BrainError, current_sessions, default_path, index_format
from brain.cli import package, service


@dataclass(frozen=True)
class Plan:
    package: package.Package
    target: str
    path: Path
    version: int | None
    watcher: dict[str, str] | None

    @property
    def replace(self) -> bool:
        return bool(self.target and (self.package.refresh or self.target != self.package.revision))

    @property
    def migrate(self) -> bool:
        return self.version is not None and self.version < INDEX_FORMAT


def inspect(db: Path | None, *, local: bool, automatic: bool = False) -> Plan:
    try:
        app = (package.Package(package.launcher(), "local only") if local
               else package.installed(bootstrap=not automatic))
        watcher = service.watcher(app.program)
    except (ValueError, KeyError, TypeError, AttributeError, IndexError) as exc:
        raise BrainError("Cannot identify this installation or watcher. Nothing updated.") from exc
    saved = watcher or {}
    if db is None and not os.environ.get("BRAIN_DB"):
        if saved.get("BRAIN_DB"):
            db = Path(saved["BRAIN_DB"])
        elif saved.get("XDG_DATA_HOME") and not os.environ.get("XDG_DATA_HOME"):
            db = Path(saved["XDG_DATA_HOME"]) / "brain" / "index.db"
    path = (db or default_path()).resolve()
    version = index_format(path)
    try:
        target = package.latest(timeout=2 if automatic else 10) if app.revision else ""
    except (OSError, BrainError):
        if not automatic:
            raise
        target = ""  # an unreachable upstream must not hide a local migration
    return Plan(app, target, path, version, watcher)


def describe(plan: Plan) -> None:
    app = plan.package
    if plan.replace and plan.target == app.revision:
        print(f"Refresh the installed copy from {app.checkout} at {plan.target[:8]}")
    elif plan.replace:
        print(f"Brain ({app.owner}) {app.revision[:8]} → {plan.target[:8]} on main")
        if app.checkout:
            print(f"Fast-forward clean checkout at {app.checkout}")
    elif plan.target:
        print(f"Brain ({app.owner}) is current at {app.revision[:8]}")
    else:
        print(f"Software unchanged ({app.owner})")
    if plan.migrate:
        print(f"Index {plan.version} → {INDEX_FORMAT} · automatic backup and one scan of available transcripts")
    elif plan.version is None:
        print("No existing index to migrate")
    elif plan.version > INDEX_FORMAT:
        print(f"Index format {plan.version} needs a newer Brain")
    else:
        print(f"Index format {INDEX_FORMAT} is current")


def cache() -> Path:
    root = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
    return (root if root.is_absolute() else Path.home() / ".cache") / "brain"


@contextmanager
def locked():
    # The lock spans the package manager and the new program. A process exit
    # releases the lock. SQLite separately serializes migrations by index.
    import fcntl

    cache().mkdir(mode=0o700, parents=True, exist_ok=True)
    with (cache() / "update.lock").open("a") as lock:
        try:
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as exc:
            raise BrainError("Another Brain update is running") from exc
        yield


def finish(path: Path) -> None:
    """Run inside the installed version, including after a package replacement."""
    previous = index_format(path)
    if previous is None:
        return
    with Brain(path) as brain:
        if previous < INDEX_FORMAT:
            print(f"Saved the old format under {path}.v{previous}-*/")
        # Also finishes a scan interrupted after a previous schema commit.
        result = brain.index()
        total, unverified = brain.verification_counts()
    print(f"Format {INDEX_FORMAT} · {total} sessions · {unverified} unverified or incomplete")
    if result.errors:
        print(f"Kept indexed history. {len(result.errors)} scan warnings.", file=sys.stderr)
        for error in result.errors[:3]:
            print(error, file=sys.stderr)


def apply(plan: Plan) -> None:
    if not plan.replace and plan.version is not None and plan.version > INDEX_FORMAT:
        raise BrainError(f"Index format {plan.version} is newer than this Brain. Left it unchanged.")
    pause = plan.watcher is not None and (plan.replace or plan.migrate)
    with locked(), service.paused() if pause else nullcontext():
        # Preserve configured transcript locations without rewriting the service.
        defaults = {k: v for k, v in (plan.watcher or {}).items() if k not in os.environ}
        if plan.replace or plan.package.program != package.launcher():
            sys.stdout.flush()
            if plan.replace:
                package.upgrade(plan.package, plan.target)
            # Do not migrate a new index with code imported before the update.
            command = [str(plan.package.program), "--db", str(plan.path), "self-update", "--finish"]
            result = subprocess.run(command, env=defaults | dict(os.environ), stdin=subprocess.DEVNULL)
            if result.returncode:
                raise BrainError("Software updated. Local setup failed. Retry `brain self-update --local`.")
        else:
            os.environ.update(defaults)
            try:
                finish(plan.path)
            finally:
                for name in defaults:
                    os.environ.pop(name, None)


def run(args) -> None:
    if args.finish:
        if not args.db or args.check or args.local:
            raise BrainError("Invalid update continuation")
        finish(args.db.resolve())
        return
    plan = inspect(args.db, local=args.local)
    describe(plan)
    if args.check:
        if plan.replace or plan.migrate:
            command = (["brain"] if plan.package.program == package.launcher()
                       else ["uvx", "--isolated", f"git+{package.UPSTREAM}"])
            if args.db:
                command.extend(["--db", str(plan.path)])
            command.append("self-update")
            if args.local:
                command.append("--local")
            print(f"Run `{shlex.join(command)}` to apply")
        return
    apply(plan)


def offer(path: Path) -> None:
    """Only the human browser can check automatically. Failure must not block it."""
    if (current_sessions() or not sys.stderr.isatty() or any(os.environ.get(name) for name in
            ("CI", "NO_UPDATE_NOTIFIER", "BRAIN_NO_UPDATE_CHECK", "CLAUDE_CODE_ENTRYPOINT", "PI_CODING_AGENT"))):
        return
    try:
        stamp = cache() / "update-check"
        if stamp.exists() and 0 <= time.time() - stamp.stat().st_mtime < 86400:
            return
        plan = inspect(path, local=bool(os.environ.get("UV_OFFLINE")), automatic=True)
        if not plan.package.revision and not plan.migrate:
            return
        stamp.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        stamp.touch(mode=0o600)
    except (BrainError, OSError, ValueError, KeyError, TypeError, sqlite3.Error, SystemExit):
        return
    if not plan.replace and not plan.migrate:
        return
    describe(plan)
    try:
        if input("Update Brain automatically now? [y/N] ").strip().lower() not in ("y", "yes"):
            return
    except EOFError:
        return
    apply(plan)
    if plan.replace:
        os.execv(plan.package.program, [str(plan.package.program), *sys.argv[1:]])
