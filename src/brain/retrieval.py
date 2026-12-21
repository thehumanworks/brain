"""Select one piece of project evidence, or abstain. No recency fallback."""

import hashlib
import json
import re
import sqlite3
from collections import defaultdict
from collections.abc import Iterable, Iterator
from dataclasses import dataclass, replace
from itertools import chain
from pathlib import Path

from brain.api import Brain
from brain.brief import CODEX_REQUEST, NOT_PROMPT, bridged, current_sessions
from brain.checkpoints import Checkpoint, Checkpoints
from brain.db import default_path
from brain.project import project_cwds, project_root
from brain.sources import AGENTS

# Request scaffolding is weak evidence of a shared topic. Repetition earns no votes.
STOP = frozenset("""
    about add after again agent all also and are before brain can change changes check code
    coding continue could debug did do does done earlier file files find fix for from help
    handle here how implement improve into issue just last latest like look make need new now old our past
    please previous project refactor refresh repo repository request resume review run session should
    some start task test tests that the their then there these they this tool tools update
    use want was what when where which why will with work working would you your
""".split())
TERM = re.compile(r"\w+(?:[./-]\w+)*")
SYMBOL = re.compile(r"[a-z][A-Z]|[A-Z]{6,}|\w_\w|\w+/\w+|\w+-\d+|\w+\.[A-Za-z]\w*")


@dataclass(frozen=True, slots=True)
class ReplyMatch:
    agent: str
    session_id: str
    id: int
    ts: int | None
    text: str
    matched: tuple[str, ...]
    ref: str = ""


@dataclass(frozen=True, slots=True)
class TaskMatch:
    task: str
    revision: int
    status: str
    ts: int
    text: str
    matched: tuple[str, ...]
    ref: str


def _fingerprint(*parts) -> str:
    """An equality check for a citation, never an authorization mechanism."""
    return hashlib.blake2s(json.dumps(parts).encode(), digest_size=12).hexdigest()


def _task_ref(project: str, c: Checkpoint) -> str:
    return "t." + _fingerprint(project, c.task, c.revision, c.recorded_at, c.status,
                               c.goal, c.progress, c.next_step, c.head, c.files)


def _open_task(store: Checkpoints, c: Checkpoint, matched: tuple[str, ...],
               excluded: set[str]) -> TaskMatch | None:
    if c.status == "done" or (c.source and c.source.partition(":")[2] in excluded):
        return None
    checked = store.resume(c.task)
    ref = _task_ref(store.project, c)
    if _task_ref(store.project, checked) != ref or checked.head_changed or checked.changed_files:
        return None
    return TaskMatch(c.task, c.revision, c.status, c.recorded_at,
                     f"{c.progress} Next: {c.next_step}", matched, ref)


def _terms(task: str) -> dict[str, bool]:
    """Map each signal to whether it has the shape of a distinctive code identifier."""
    terms = {}
    for word in TERM.findall(task):
        key = word.casefold()
        if 3 <= len(key) <= 100 and key not in STOP and not key.isdecimal() and key.strip("_"):
            terms[key] = terms.get(key, False) or bool(SYMBOL.search(word))
    return terms


def _match(terms: dict[str, bool], text: str) -> tuple[str, ...]:
    text = text.casefold()
    matched = tuple(t for t in terms if re.search(r"(?<!\w)" + re.escape(t) + r"(?!\w)", text))
    if len(matched) < 2 and not any(terms[t] for t in matched):
        return ()
    if any(strong and word not in matched for word, strong in terms.items()):
        return ()
    return matched if 4 * len(matched) >= 3 * len(terms) else ()


def _turns(db: sqlite3.Connection, agent: str, session: str, hits: set[int]) -> Iterator[tuple[int, int]]:
    """Pair a genuine request with its own turn-ending reply, never a later turn."""
    rows = db.execute(
        "SELECT id, role, kind, dialogue FROM messages WHERE agent = ? AND session_id = ? ORDER BY ts, id",
        (agent, session),
    )
    prompt = answer = None
    for mid, role, kind, dialogue in chain(rows, [(None, "user", "text", False)]):
        if role == "user" and kind == "text":
            if prompt and answer and (prompt in hits or answer in hits):
                yield prompt, answer
            prompt, answer = mid if dialogue else None, None
        elif kind in ("tool_call", "tool_result", "thinking"):
            answer = None
        elif role == "assistant" and kind == "text":
            answer = mid if dialogue else None


def _cite(project: str, reply: ReplyMatch, left: int | None = None) -> ReplyMatch:
    """Keep the same neighborhood on lookup without storing the user's query."""
    text = " ".join(reply.text.split())
    if left is None:
        start = min((m.start() for t in reply.matched if (m := re.search(re.escape(t), text, re.I))),
                    default=0)
        left = max(0, min(start - 80, len(text) - 316)) if len(text) > 320 else 0
    key = _fingerprint(project, reply.agent, reply.session_id, reply.id, reply.ts, reply.text, left)
    if len(text) > 320:
        text = ("… " if left else "") + text[left:left+316] + (" …" if left + 316 < len(text) else "")
    return replace(reply, text=text, ref=f"r.{reply.id}.{left}.{key}")


class _Rival(ReplyMatch):
    """A reply outside the selection window can veto a result but cannot be selected."""

    __slots__ = ()


def _window(db: sqlite3.Connection, rows: Iterable[tuple[str, str, int]], limit: int = 64):
    """Keep the first hits plus one objection per displaced session, up to 2*limit-1."""
    candidates = defaultdict(set)
    mirrors = set()
    additional = set()
    count = 0
    for agent, session, mid in rows:
        key = agent, session
        if key in mirrors:
            continue
        if key not in candidates and bridged(db, agent, session):
            mirrors.add(key)
            continue
        if count >= limit:
            if key in candidates:
                continue
            additional.add(key)
        candidates[key].add(mid)
        count += 1
        if len(candidates) == limit:
            break
    return candidates, additional


def _replies(db: sqlite3.Connection, path: str | Path, terms: dict[str, bool],
             exclude: set[str], *, anchor: int | None = None) -> Iterator[ReplyMatch]:
    if db.execute("PRAGMA user_version").fetchone()[0] < 4:
        return
    cwds = project_cwds(db, project_root(path))
    if not cwds:
        return
    # Only dialogue from eligible sessions can consume the candidate budget. FTS
    # supplies candidates. The same explicit evidence rule scores every source.
    if anchor is None:
        source = "messages_fts JOIN messages m ON m.id = messages_fts.rowid"
        condition, order = "messages_fts MATCH ?", "ORDER BY rank, m.id DESC"
        value = " OR ".join(f'"{t}"' for t in terms)
    else:
        source = "messages m"
        condition, order, value = "m.id = ? AND m.role = 'assistant'", "", anchor
    rows = db.execute(
        f"""SELECT m.agent, m.session_id, m.id
            FROM {source}
            JOIN sessions s USING (agent, session_id)
            WHERE {condition} AND m.kind = 'text' AND m.role IN ('user', 'assistant')
              AND m.dialogue = 1 AND s.recall_state = 1
              AND s.parent_id IS NULL AND s.cwd IN (SELECT value FROM json_each(?))
              AND m.session_id NOT IN (SELECT value FROM json_each(?))
              AND m.agent IN (SELECT value FROM json_each(?))
            {order}""",
        (value, json.dumps(cwds), json.dumps(sorted(exclude)), json.dumps(AGENTS)),
    )
    candidates, additional = _window(db, rows)
    for (agent, session), hits in candidates.items():
        match = _Rival if (agent, session) in additional else ReplyMatch
        for prompt, answer in _turns(db, agent, session, hits):
            request = db.execute("SELECT text FROM messages WHERE id = ?", (prompt,)).fetchone()[0]
            request = request.split(CODEX_REQUEST, 1)[-1].strip()
            if not request or NOT_PROMPT.match(request):
                continue
            ts, reply = db.execute("SELECT ts, text FROM messages WHERE id = ?", (answer,)).fetchone()
            if len(reply.strip()) < 16 or request.split() == reply.split():
                continue
            matched = _match(terms, request + "\n" + reply) if anchor is None else ()
            if matched or answer == anchor:
                yield match(agent, session, answer, ts, reply, matched)


def recall(task: str, *, path: str | Path = ".", db: str | Path | None = None,
           exclude: Iterable[str | None] = ()) -> TaskMatch | ReplyMatch | None:
    """Prefer verified-local open work. Ties across distinct tasks or replies abstain."""
    if len(task) > 4096:
        return None
    task = task.split(CODEX_REQUEST, 1)[-1].strip()
    if NOT_PROMPT.match(task):
        return None
    terms = _terms(task)
    if len(terms) > 16 or (len(terms) < 2 and not any(terms.values())):
        return None
    excluded = set(filter(None, exclude)) | set(current_sessions())
    store = Checkpoints(path, db=db)
    tasks = []
    for c in store.latest():
        topic = " ".join((c.task, c.goal, c.progress, c.next_step or "", *c.files))
        if matched := _match(terms, topic):
            tasks.append((c, matched))
    if tasks:
        tasks.sort(key=lambda pair: len(pair[1]), reverse=True)
        c, matched = tasks[0]
        if len(tasks) > 1 and len(tasks[1][1]) == len(matched):
            return None
        return _open_task(store, c, matched, excluded)

    index = Path(db) if db is not None else default_path()
    if not index.exists():
        return None
    with Brain(index, readonly=True, timeout=0.2) as reader, reader.snapshot():
        best = {}
        for reply in _replies(reader.db, path, terms, excluded):
            key = reply.agent, reply.session_id
            # Equal coverage in one conversation means the later answer wins.
            if key not in best or len(reply.matched) >= len(best[key].matched):
                best[key] = reply
    # A rival tied on coverage can challenge the content but cannot replace the citation.
    winners = sorted(best.values(), key=lambda r: (len(r.matched), not isinstance(r, _Rival),
                                                   r.ts or 0, r.id), reverse=True)
    if not winners or isinstance(winners[0], _Rival):
        return None
    top = winners[0]
    if any(len(r.matched) == len(top.matched) and r.text != top.text for r in winners[1:]):
        return None
    # Disagreement after the first 320 characters still matters.
    return _cite(store.project, top)


def open_reference(ref: str, *, path: str | Path = ".", db: str | Path | None = None,
                   exclude: Iterable[str | None] = ()) -> TaskMatch | ReplyMatch | None:
    """Resolve one citation in the receiving project. A stale reference never falls back."""
    store = Checkpoints(path, db=db)
    excluded = set(filter(None, exclude)) | set(current_sessions())
    if re.fullmatch(r"t\.[0-9a-f]{24}", ref):
        for c in store.latest():
            if _task_ref(store.project, c) == ref:
                return _open_task(store, c, (), excluded)
        return None
    match = re.fullmatch(r"r\.([0-9]{1,19})\.([0-9]{1,6})\.[0-9a-f]{24}", ref)
    index = Path(db) if db is not None else default_path()
    if not match or not index.exists() or int(match[1]) >= 1 << 63:
        return None
    with Brain(index, readonly=True, timeout=0.2) as reader, reader.snapshot():
        for reply in _replies(reader.db, path, {}, excluded, anchor=int(match[1])):
            cited = _cite(store.project, reply, int(match[2]))
            if cited.ref == ref:
                return cited
    return None
