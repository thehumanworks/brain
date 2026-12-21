"""Briefs: what the latest sessions in a project were asked, how they ended and what they
changed, short enough to start a new session with."""

import json
import os
import re
import sqlite3
import subprocess
from collections import Counter
from pathlib import Path

from brain.models import Brief, Commit, Session
from brain.project import checkout, checkout_env, project_cwds, project_root
from brain.query import SESSION_COLUMNS
from brain.sources import AGENTS

# Where each agent tells the commands it runs which session they run in.
SESSION_ENV = {"claude": "CLAUDE_CODE_SESSION_ID", "codex": "CODEX_THREAD_ID", "pi": "PI_SESSION_ID"}

# User messages the agent wrote rather than the user: command output, notifications, context,
# interruptions, a summary carried over from an earlier session, and slash commands like /model.
NOT_PROMPT = re.compile(r"\s*(<[a-z][\w-]*[ >]|\[Request interrupted|This session is being continued "
                        r"from a previous conversation|/[a-z][\w:-]*(\s|$))")
CODEX_REQUEST = "## My request for Codex:"  # Codex Desktop puts attachments before the prompt

# Pi's claude-bridge provider runs Pi sessions through Claude Code, which keeps transcripts of
# its own: copies of the Pi session, which call Pi's tools through an MCP server.
BRIDGE_TOOL = r"mcp\_\_custom-tools\_\_%"

# Writing a file: Claude Code's and Pi's tools, with the file among their first arguments, and
# Codex's patches (inside its `exec` scripts, their newlines are still escaped).
EDIT = re.compile(r"(?:Edit|MultiEdit|Write|NotebookEdit|edit|write)\n(?:[^\n]*\n){0,3}?"
                  r"(?:file_path|notebook_path|path): ([^\n]+)")
PATCH = re.compile(r"\*\*\* (?:(?:Update|Add|Delete) File|Move to): (.+?)(?=\\n|\"|$)", re.M)

# `git commit` output: "[main 1a2b3c4] Subject" over " 3 files changed, …".
COMMIT = re.compile(r"\[([^\]\n]+?)(?: \(root-commit\))? ([0-9a-f]{7,40})\] ([^\n]+?)"
                    r"(?:\n|\\n)\s*\d+ files? changed")
# A quiet `git commit -q` prints nothing, so its subject comes from the call: the first -m, or
# the first line of a message read from a heredoc (-F -). Only shell calls count; a file being
# written can hold `git commit` too.
SHELL_TOOLS = ("Bash", "bash", "exec", "exec_command", "shell", "local_shell_call")
COMMIT_CALL = re.compile(r"git (?:-C \S+ )?commit\b(?:[^\n]*?-m ?(['\"])(.+?)(?<!\\)\1|[^\n]*?"
                         r"<<-? ?['\"]?(\w+)['\"]?(?:\n|\\n)(.+?)(?=\n|\\n))")


# Where a session leaves what the next one should know: a file a session, named for it.
HANDOVERS = Path(".agents") / "brain"


def handovers(path: str | Path, exclude: list[str]) -> list[Path]:
    """The handover files of `path`'s project, last written first: `.agents/brain/*.md` in its
    checkout and in its main checkout, which is where a worktree's are when git does not track
    them. Those named for a session in `exclude` are left out."""
    written = {}
    for top in dict.fromkeys(checkout(path)):
        try:
            directory = top / HANDOVERS
            if directory.resolve() != directory:
                continue
            for file in directory.glob("*.md"):
                if file.stem not in exclude and not file.is_symlink() and file.is_file():
                    written[file] = file.stat().st_mtime_ns
        except OSError:
            continue
    return sorted(written, key=lambda p: (-written[p], str(p)))


def current_sessions() -> list[str]:
    return [v for name in SESSION_ENV.values() if (v := os.environ.get(name))]


def recent(db: sqlite3.Connection, path: str | Path, limit: int,
           exclude: list[str]) -> list[Brief]:
    """Briefs of the `limit` latest sessions in `path`'s project, other than `exclude`, Claude
    Code's copies of Pi sessions and sessions without a prompt."""
    root = project_root(path)
    cwds = project_cwds(db, root)
    rows = db.execute(
        f"""SELECT {SESSION_COLUMNS} FROM sessions s
            WHERE parent_id IS NULL AND cwd IN (SELECT value FROM json_each(?))
            ORDER BY updated_at DESC, agent, session_id""",
        (json.dumps(cwds),),
    )
    briefs, titles = [], set()
    for session in (Session(**dict(r)) for r in rows):
        if len(briefs) >= limit:
            break
        # A title seen already is a rerun, such as a scheduled task's: only the latest counts.
        if (session.agent not in AGENTS or session.session_id in exclude
                or (session.title and session.title in titles)
                or bridged(db, session.agent, session.session_id)):
            continue
        found = brief(db, session, root)
        if found.prompts and (found.outcome or found.files or found.commits):
            briefs.append(found)
            titles.add(session.title)
    return briefs


def bridged(db: sqlite3.Connection, agent: str, session: str) -> bool:
    """Whether this is Claude Code's copy of a Pi session: it called Pi's tools."""
    return agent == "claude" and db.execute(
        "SELECT 1 FROM messages WHERE agent = 'claude' AND session_id = ? AND kind = 'tool_call' "
        "AND text LIKE ? ESCAPE '\\' LIMIT 1",
        (session, BRIDGE_TOOL),
    ).fetchone() is not None


def brief(db: sqlite3.Connection, s: Session, repo: Path | None = None) -> Brief:
    """`s` in brief; with `repo`, its commits are those the repository there has."""
    key = (s.agent, s.session_id)
    kind = "kind"
    if db.execute("PRAGMA user_version").fetchone()[0] >= 4:
        kind = "CASE WHEN kind = 'text' AND dialogue = 0 THEN 'activity' ELSE kind END"
    rows = db.execute(
        f"SELECT id, role, {kind} AS kind, CASE WHEN role = 'user' THEN substr(text, 1, 200) END AS head "
        "FROM messages WHERE agent = ? AND session_id = ? ORDER BY ts, id", key,
    ).fetchall()
    prompts = [r["id"] for r in rows if is_prompt(r)]

    # The outcome is the last reply that ended its turn: walking back from the end, a reply
    # counts until a tool call or result says the agent carried on after it.
    answer, after = None, len(rows)
    clean = True
    for i in range(len(rows) - 1, -1, -1):
        r = rows[i]
        if r["kind"] in ("tool_call", "tool_result", "activity"):
            clean = False
        elif r["role"] == "user" and r["kind"] == "text":
            clean = True
        elif clean and r["role"] == "assistant" and r["kind"] == "text":
            answer, after = r["id"], i + 1
            break
    finished = answer is not None and not any(
        r["kind"] in ("tool_call", "tool_result", "activity") or is_prompt(r) for r in rows[after:])

    text = lambda id_: db.execute("SELECT text FROM messages WHERE id = ?", (id_,)).fetchone()[0]
    last_prompt = text(prompts[-1]) if prompts else None
    if last_prompt and CODEX_REQUEST in last_prompt:
        last_prompt = last_prompt.split(CODEX_REQUEST, 1)[1].strip()
    found = commits(db, s)
    if repo:
        found = in_repo(found, repo)
    return Brief(s, len(prompts), last_prompt, text(answer) if answer else None, finished,
                 changed_files(db, s), found)


def is_prompt(row) -> bool:
    return row["role"] == "user" and row["kind"] == "text" and not NOT_PROMPT.match(row["head"])


def changed_files(db: sqlite3.Connection, s: Session) -> list[str]:
    counts = Counter()
    for (call,) in db.execute(
            "SELECT text FROM messages WHERE agent = ? AND session_id = ? AND kind = 'tool_call' "
            "ORDER BY ts, id", (s.agent, s.session_id)):
        if m := EDIT.match(call):
            paths = [m.group(1)]
        else:
            paths = PATCH.findall(call)
        for p in paths:
            p = p.strip()
            if p:
                counts[os.path.normpath(os.path.join(s.cwd or "/", os.path.expanduser(p)))] += 1
    return [p for p, _ in counts.most_common()]  # ties keep the order they were first seen


def commits(db: sqlite3.Connection, s: Session) -> list[Commit]:
    """Commits as `git commit` printed them, and quiet ones by the subject they were given,
    with the hash `git log --oneline` later showed for it, if it did."""
    key = (s.agent, s.session_id)
    found = {}
    for (output,) in db.execute(
            "SELECT text FROM messages WHERE agent = ? AND session_id = ? AND kind = 'tool_result' "
            "AND text LIKE '%changed%' ORDER BY ts, id", key):
        for branch, sha, subject in COMMIT.findall(output):
            found[unescape(subject)] = Commit(sha, branch, unescape(subject))  # amended: the last
    for (call,) in db.execute(
            "SELECT text FROM messages WHERE agent = ? AND session_id = ? AND kind = 'tool_call' "
            "AND text LIKE '%git %commit%' ORDER BY ts, id", key):
        if call.split("\n", 1)[0] not in SHELL_TOOLS:
            continue
        for m in COMMIT_CALL.finditer(call):
            subject = unescape(m.group(2) or m.group(4)).split("\n")[0]
            if subject and subject not in found and subject != m.group(3):
                found[subject] = Commit(logged_hash(db, s, subject), "", subject)
    return list(found.values())


def in_repo(commits: list[Commit], repo: Path) -> list[Commit]:
    """The commits the git repository at `repo` has, and those without a hash; all of them if
    git can't tell. The output of commands in other repositories, or of searching old
    transcripts, holds commit lines too."""
    hashes = [c.hash for c in commits if c.hash]
    if not hashes or not (repo / ".git").exists():
        return commits
    try:
        out = subprocess.run(["git", "-C", str(repo), "--git-dir=.git", "cat-file", "--batch-check"],
                             input="\n".join(hashes) + "\n", env=checkout_env(),
                             capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return commits
    if out.returncode:
        return commits
    known = {h for h, line in zip(hashes, out.stdout.splitlines()) if line.split()[1:2] == ["commit"]}
    return [c for c in commits if not c.hash or c.hash in known]


def logged_hash(db: sqlite3.Connection, s: Session, subject: str) -> str:
    for (output,) in db.execute(
            "SELECT text FROM messages WHERE agent = ? AND session_id = ? AND kind = 'tool_result' "
            "AND instr(text, ?) ORDER BY ts, id", (s.agent, s.session_id, subject)):
        if m := re.search(r"\b([0-9a-f]{7,12}) (?:\([^)]*\) )?" + re.escape(subject), output):
            return m.group(1)
    return ""


def unescape(text: str) -> str:
    return text.replace('\\"', '"').replace("\\n", "\n").strip()
