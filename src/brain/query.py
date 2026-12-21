"""Reading the index: ranked search, session listing and session replay."""

import json
import re
import sqlite3
import time
from dataclasses import dataclass
from datetime import datetime

from brain.errors import BrainError, MessageNotFound
from brain.models import Hit, Message, MessagePage, Session

# Tool calls (whole files written), tool output and injected context match a lot of words
# without being what was said, so their BM25 scores (negative, lower is better) are scaled
# towards zero.
KIND_WEIGHT = """CASE m.kind WHEN 'text' THEN 1.0 WHEN 'summary' THEN 1.0 WHEN 'thinking' THEN 0.8
                 ELSE 0.5 END"""

# A session's title, or else its first prompt: subagents and most short sessions have no title,
# and a subagent's first prompt is the task it was given.
TITLE = """coalesce(s.custom_title, s.title, (
    SELECT substr(p.text, 1, 100) FROM messages p
    WHERE p.agent = s.agent AND p.session_id = s.session_id AND p.role = 'user' AND p.kind = 'text'
    ORDER BY p.ts, p.id LIMIT 1))"""

# A `Session`'s fields, from `sessions s`.
SESSION_COLUMNS = f"""agent, session_id, parent_id, nullif(cwd, '') AS cwd, {TITLE} AS title,
    started_at, updated_at, messages, path"""


@dataclass
class Filters:
    agent: str | None = None
    project: str | None = None  # substring of the session's working directory
    since: int | None = None  # unix ms
    role: str | None = None
    cwds: list[str] | None = None  # None is unscoped, [] must match nothing

    def sql(self, *, sessions: bool = False) -> tuple[str, dict]:
        where, params = [], {}
        source = "s" if sessions else "m"
        if self.agent:
            where.append(f"{source}.agent = :agent")
            params["agent"] = self.agent
        if self.project:
            where.append("instr(lower(s.cwd), lower(:project))")
            params["project"] = self.project
        if self.cwds is not None:
            where.append("s.cwd IN (SELECT value FROM json_each(:cwds))")
            params["cwds"] = json.dumps(self.cwds)
        if self.since:
            time_column = "updated_at" if sessions else "ts"
            where.append(f"{source}.{time_column} >= :since")
            params["since"] = self.since
        if self.role and not sessions:
            where.append(f"{source}.role = :role")
            params["role"] = self.role
        return "".join(f" AND {w}" for w in where), params


def parse_since(value: str) -> int:
    """`7d`, `12h`, `2w` or an ISO date, as unix ms."""
    if m := re.fullmatch(r"(\d+)([hdw])", value):
        n, unit = int(m.group(1)), m.group(2)
        seconds = n * {"h": 3600, "d": 86400, "w": 7 * 86400}[unit]
        return int((time.time() - seconds) * 1000)
    return int(datetime.fromisoformat(value).timestamp() * 1000)


def fts_query(text: str, any_term: bool = False) -> str:
    """Plain words to an FTS5 query: each word (or "quoted phrase") must match, `word*` matches
    a prefix. Quoting every term keeps punctuation like `--delete` or `foo.py` from being read
    as FTS5 syntax."""
    terms = []
    for raw in re.findall(r'"[^"]*"|\S+', text):
        prefix = raw.endswith("*") and not raw.startswith('"')
        term = raw.strip('"').rstrip("*")
        if not re.search(r"\w", term):
            continue
        terms.append('"' + term.replace('"', '""') + '"' + ("*" if prefix else ""))
    return (" OR " if any_term else " ").join(terms)


def search(db: sqlite3.Connection, query: str, filters: Filters, limit: int = 20,
           per_session: int = 2, raw: bool = False, any_term: bool = False) -> list[Hit]:
    match = query if raw else fts_query(query, any_term)
    if not match:
        return []
    where, params = filters.sql()
    rows = db.execute(
        f"""
        WITH hits AS (
            SELECT m.id, m.agent, m.session_id, m.ts, m.role, m.kind,
                   bm25(messages_fts) * {KIND_WEIGHT} AS score
            FROM messages_fts
            JOIN messages m ON m.id = messages_fts.rowid
            JOIN sessions s ON s.agent = m.agent AND s.session_id = m.session_id
            WHERE messages_fts MATCH :match {where}
        ),
        ranked AS (
            SELECT *, row_number() OVER (PARTITION BY agent, session_id ORDER BY score) AS nth
            FROM hits
        )
        SELECT r.*, nullif(s.cwd, '') AS cwd, {TITLE} AS title, s.parent_id
        FROM ranked r JOIN sessions s USING (agent, session_id)
        WHERE r.nth <= :per_session
        ORDER BY r.score
        LIMIT :limit
        """,
        {**params, "match": match, "per_session": per_session, "limit": limit},
    ).fetchall()
    # Snippets only for the rows shown: computing one for every match is the slow part.
    results = []
    for row in rows:
        snip = db.execute(
            "SELECT snippet(messages_fts, 0, '[', ']', ' … ', 32) FROM messages_fts "
            "WHERE messages_fts MATCH ? AND rowid = ?",
            (match, row["id"]),
        ).fetchone()[0]
        results.append(Hit(**dict(row), snippet=snip))
    return results


def sessions(db: sqlite3.Connection, filters: Filters, limit: int = 20,
             subagents: bool = False) -> list[Session]:
    """The `limit` most recently updated sessions, without subagents unless asked for."""
    where, params = filters.sql(sessions=True)
    if not subagents:
        where += " AND parent_id IS NULL"
    return [Session(**dict(r)) for r in db.execute(
        f"SELECT {SESSION_COLUMNS} FROM sessions s WHERE 1 {where} "
        "ORDER BY updated_at DESC, agent, session_id LIMIT :limit",
        {**params, "limit": limit},
    )]


def find_sessions(db: sqlite3.Connection, ref: str, agent: str | None = None) -> list[Session]:
    """An exact id outranks partial matches, including newer sessions."""
    if not ref:
        return []
    return [Session(**dict(r)) for r in db.execute(
        f"""SELECT {SESSION_COLUMNS} FROM sessions s
           WHERE (:agent IS NULL OR agent = :agent)
             AND (session_id = :ref OR substr(lower(session_id), 1, length(:ref)) = lower(:ref)
                  OR (length(:flat) >= 6 AND
                      substr(replace(lower(session_id), '-', ''), -length(:flat)) = :flat))
           ORDER BY session_id = :ref DESC, updated_at DESC, agent, session_id LIMIT 10""",
        {"ref": ref, "agent": agent, "flat": ref.replace("-", "").lower()},
    )]


def page(db: sqlite3.Connection, agent: str, session_id: str, offset: int = 0, limit: int | None = 30,
         anchor: int | None = None, context: int = 5, tools: bool = True,
         keep: int | None = None) -> MessagePage:
    """`limit` messages from `offset`, or from `context` before `anchor`; without `tools`, tool
    calls and results other than `keep` are left out. Run it in one transaction, so the total,
    the anchor's position and the rows agree. `limit=None` requests a symmetric window
    around a retained anchor, or the full conversation if no anchor was supplied."""
    if context < 0:
        raise BrainError("context must be nonnegative")
    where = "agent = :agent AND session_id = :session"
    params = {"agent": agent, "session": session_id, "keep": keep}
    if not tools:
        where += " AND (kind NOT IN ('tool_call', 'tool_result') OR id = :keep)"
    total = db.execute(f"SELECT count(*) FROM messages WHERE {where}", params).fetchone()[0]
    if anchor is not None:
        if not -(1 << 63) <= anchor < 1 << 63:
            raise MessageNotFound(anchor, session_id)
        target = db.execute(
            "SELECT ts FROM messages WHERE agent = :agent AND session_id = :session AND id = :anchor",
            {**params, "anchor": anchor},
        ).fetchone()
        if target is None:
            raise MessageNotFound(anchor, session_id)
        # Find the insertion position even when hiding tools hides the anchor.
        # SQLite sorts NULL timestamps first; equal timestamps use message IDs.
        position = db.execute(
            f"SELECT count(*) FROM messages WHERE {where} AND (ts < :ts "
            "OR (ts IS NULL AND :ts IS NOT NULL) OR (ts IS :ts AND id < :anchor))",
            {**params, "anchor": anchor, "ts": target["ts"]},
        ).fetchone()[0]
        offset = max(0, position - context)
        if limit is None:
            limit = min(total, position - offset + 1 + context)
    offset = max(0, min(offset, max(0, total - 1)))
    rows = db.execute(
        f"SELECT id, ts, role, kind, text FROM messages WHERE {where} "
        "ORDER BY ts, id LIMIT :limit OFFSET :offset",
        {**params, "limit": total if limit is None else limit, "offset": offset},
    )
    return MessagePage([Message(**dict(r)) for r in rows], offset, total)


def short_id(session_id: str) -> str:
    """The last 8 hex digits: UUIDv7 ids (Codex, Pi) share their leading, time-based digits."""
    flat = session_id.replace("-", "")
    return flat[-8:]
