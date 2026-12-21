"""Follow every transcript and add what was written since the last run to the index.

Each transcript has a checkpoint: how many bytes of it were read, and a fingerprint of the last
line read. A file whose size and mtime are unchanged is skipped without opening it; otherwise
reading resumes at the checkpoint, unless the fingerprint no longer matches the bytes there (the
file was rewritten), in which case it is read again from the start. Messages are keyed by their
time and content, so neither reading a line twice nor an agent writing a message out again
under a new id (Claude Code does, on compaction) stores it twice.
"""

import hashlib
import json
import sqlite3
import time
from compression import zstd
from pathlib import Path

from brain.db import require_current
from brain.models import IndexResult
from brain.project import common_cwd
from brain.sources import PARSERS, SourceFile, codex_root, discover

# Messages written per transaction: bounds memory on a first read of a large transcript and how
# long a search waits for the write lock.
BATCH = 2000


def digest(line: bytes) -> str:
    return hashlib.blake2b(line, digest_size=8).hexdigest()


def message_key(m) -> str:
    if m.ts is None:
        m.text.encode()  # otherwise the hash below already checks UTF-8 encodability
        m.source_id.encode()
        return m.source_id
    return f"{m.ts}:{digest(f'{m.role}/{m.kind}/{m.text}'.encode())}"


def open_bytes(path: Path):
    return zstd.open(path, "rb") if path.suffix == ".zst" else open(path, "rb")


def index_all(db: sqlite3.Connection, progress=None, *, recheck: bool = False) -> IndexResult:
    """Index every transcript; `progress(done, total, result)` is called every 100 files."""
    started = time.monotonic()
    require_current(db)
    result = IndexResult()
    sources = list(discover())
    for n, src in enumerate(sources):
        if progress and n % 100 == 0:
            progress(n, len(sources), result)
        try:
            index_file(db, src, result, recheck=recheck)
        except (OSError, EOFError, zstd.ZstdError) as e:
            result.errors.append(f"{src.path}: {e}")
    try:
        index_codex_titles(db, result, recheck=recheck)
    except OSError as e:
        result.errors.append(f"codex titles: {e}")
    result.seconds = time.monotonic() - started
    return result


def index_file(db: sqlite3.Connection, src: SourceFile, result: IndexResult, *, recheck=False) -> None:
    try:
        st = src.path.stat()
    except FileNotFoundError:
        return  # gone since discovery
    cp = None if recheck else db.execute("SELECT * FROM checkpoints WHERE key = ?", (src.key,)).fetchone()
    if cp and (cp["path"], cp["size"], cp["mtime_ns"]) == (str(src.path), st.st_size, st.st_mtime_ns):
        return

    parse = PARSERS[src.agent]
    stat = (st.st_size, st.st_mtime_ns)
    added = 0
    with open_bytes(src.path) as f:
        pos, last = 0, b""
        if cp and cp["offset"]:
            f.seek(cp["offset"] - cp["last_len"])
            tail = f.read(cp["last_len"])
            if digest(tail) == cp["last_hash"]:
                pos, last = cp["offset"], tail
            else:
                f.seek(0)
                result.rereads += 1

        # Full replays retain the old IDs. Only an append can preserve their
        # first-seen order. Incremental scans never need the old key sequence.
        ranks = {}
        if not pos:
            keys = db.execute("SELECT source_id FROM messages WHERE agent = ? AND session_id = ? "
                              "ORDER BY id", (src.agent, src.session_id))
            ranks = {key: i for i, (key,) in enumerate(keys)}
        verified = 0
        rows, meta = [], {}
        invalid, first_invalid = 0, None
        for line in f:
            if not line.endswith(b"\n"):
                break  # still being written: picked up once it is finished
            offset = pos
            pos += len(line)
            last = line
            try:
                # An escaped type can be a real turn boundary. A broken line
                # without a recognizable type can hide one just as easily.
                rec = json.loads(line)
                if not isinstance(rec, dict):
                    raise ValueError("not an object")
                parsed = parse(rec, offset)
                for value in parsed.meta.values():
                    if value is not None:
                        if not isinstance(value, str) or "\0" in value:
                            raise ValueError("invalid metadata")
                        value.encode()
                # Validate the whole record before extending the batch. An escaped
                # unpaired surrogate parses as JSON but cannot be bound to SQLite.
                messages = [(src.agent, src.session_id, message_key(m), m.ts, m.role, m.kind, m.text,
                             m.dialogue)
                            for m in parsed.messages]
            except (ValueError, RecursionError):
                if first_invalid is None:
                    first_invalid = offset
                invalid += 1
                meta["gap"] = True
                continue
            for k, v in parsed.meta.items():
                if k == "cwd" and v:
                    meta[k] = common_cwd(meta.get(k), v)
                elif v and (k not in meta or k in ("title", "custom_title")):
                    meta[k] = v
            for row in messages:
                if verified >= len(ranks):
                    break
                rank = ranks.get(row[2], len(ranks))
                if rank > verified:  # new or reordered key before the old prefix ended
                    meta["gap"] = True
                    ranks.clear()
                    break
                if rank == verified:  # a lower rank is a duplicate
                    verified += 1
            rows.extend(messages)
            if len(rows) >= BATCH:
                # An intermediate commit proves only that [0, pos) was read. Publish
                # the file's size for the unchanged-file fast path only at EOF.
                # Recheck from zero on interruption until the old prefix agrees.
                offset, tail = (0, b"") if verified < len(ranks) else (pos, last)
                added += write(db, src, rows, meta, offset, tail, (-1, st.st_mtime_ns))
                rows, meta = [], {}
        if verified < len(ranks):  # the rewritten file lost part of the old prefix
            meta["gap"] = True
        added += write(db, src, rows, meta, pos, last, stat)

    if added:
        result.files += 1
        result.messages += added
    if invalid:
        result.errors.append(f"{src.path}: skipped {invalid} malformed record(s), "
                             f"first at byte {first_invalid}")


def write(db, src: SourceFile, rows, meta, pos: int, last: bytes, stat) -> int:
    """Store a batch of messages, its session's metadata and the checkpoint after it, together."""
    times = [r[3] for r in rows if r[3] is not None]
    db.execute("BEGIN IMMEDIATE")
    try:
        require_current(db)
        previous = db.execute("SELECT cwd FROM sessions WHERE agent = ? AND session_id = ?",
                              (src.agent, src.session_id)).fetchone()
        cwd = common_cwd(previous[0] if previous else None, meta.get("cwd"))
        if src.agent == "codex" and previous is None:
            # A title can arrive before its session. Invalidate in the same commit
            # that creates the session, so a crash before the title pass is harmless.
            db.execute("DELETE FROM checkpoints WHERE key = 'codex:titles'")
        added = db.executemany(
            "INSERT OR IGNORE INTO messages (agent, session_id, source_id, ts, role, kind, text, dialogue) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rows,
        ).rowcount if rows else 0
        if added < len(rows):
            # Migration and replay keep original IDs, contents and FTS postings.
            # A timestamp-free source can reuse a key after rewriting its text.
            db.executemany(
                """UPDATE messages
                   SET dialogue = (?8 AND ts IS ?4 AND role = ?5 AND kind = ?6 AND text = ?7)
                   WHERE agent = ?1 AND session_id = ?2 AND source_id = ?3
                     AND (dialogue IS NULL OR dialogue > ?8 OR
                          (ts IS NULL AND (role != ?5 OR kind != ?6 OR text != ?7)))""",
                [r for r in rows if r[5] == "text" or r[3] is None],
            )
        db.execute(
            """
            INSERT INTO sessions (agent, session_id, parent_id, path, cwd, title, custom_title,
                                  started_at, updated_at, recall_state)
            VALUES (:agent, :session_id, :parent_id, :path, :cwd, :title, :custom_title,
                    :first, :last, :recall_state)
            ON CONFLICT (agent, session_id) DO UPDATE SET
                path = excluded.path,
                recall_state = CASE WHEN sessions.recall_state = -1 THEN -1 ELSE excluded.recall_state END,
                parent_id = coalesce(sessions.parent_id, excluded.parent_id),
                cwd = excluded.cwd,
                title = coalesce(excluded.title, sessions.title),
                custom_title = coalesce(excluded.custom_title, sessions.custom_title),
                started_at = min(coalesce(sessions.started_at, excluded.started_at),
                                 coalesce(excluded.started_at, sessions.started_at)),
                updated_at = max(coalesce(sessions.updated_at, excluded.updated_at),
                                 coalesce(excluded.updated_at, sessions.updated_at))
            """,
            {
                "agent": src.agent,
                "session_id": src.session_id,
                "parent_id": meta.get("parent_id") or src.parent_id,
                "path": str(src.path),
                "cwd": cwd,
                "title": meta.get("title"),
                "custom_title": meta.get("custom_title"),
                "recall_state": -1 if meta.get("gap") else int(stat[0] >= 0),
                "first": min(times, default=None),
                "last": max(times, default=None),
            },
        )
        if added:
            db.execute(
                "UPDATE sessions SET messages = (SELECT count(*) FROM messages "
                "WHERE agent = :a AND session_id = :s) WHERE agent = :a AND session_id = :s",
                {"a": src.agent, "s": src.session_id},
            )
        db.execute(
            "INSERT OR REPLACE INTO checkpoints (key, path, size, mtime_ns, offset, last_len, last_hash) "
            "VALUES (?, ?, ?, ?, ?, ?, ?)",
            (src.key, str(src.path), *stat, pos, len(last), digest(last)),
        )
        db.execute("COMMIT")
    except BaseException:
        db.execute("ROLLBACK")
        raise
    return added


def index_codex_titles(db: sqlite3.Connection, result: IndexResult, *, recheck=False) -> None:
    """Codex keeps thread names in an index file separate from its transcripts."""
    path = codex_root() / "session_index.jsonl"
    try:
        st = path.stat()
    except FileNotFoundError:
        return
    stat = (str(path), st.st_size, st.st_mtime_ns)
    cp = db.execute("SELECT path, size, mtime_ns FROM checkpoints WHERE key = 'codex:titles'").fetchone()
    if not recheck and cp and tuple(cp) == stat:
        return
    titles, invalid = {}, 0
    with open(path, "rb") as f:
        for line in f:
            try:
                rec = json.loads(line)
                if isinstance(rec, dict) and all(isinstance(rec.get(k), str) and rec[k]
                                                 for k in ("id", "thread_name")):
                    rec["id"].encode()
                    rec["thread_name"].encode()
                    titles[rec["id"]] = rec["thread_name"]
            except (ValueError, RecursionError):
                invalid += 1
    if invalid:
        result.errors.append(f"{path}: skipped {invalid} malformed title record(s)")
    with db:
        db.execute("BEGIN IMMEDIATE")
        require_current(db)
        db.executemany(
            "UPDATE sessions SET title = ? WHERE agent = 'codex' AND session_id = ? AND title IS NOT ?",
            [(t, i, t) for i, t in titles.items()],
        )
        db.execute(
            "INSERT OR REPLACE INTO checkpoints VALUES ('codex:titles', ?, ?, ?, 0, 0, '')", stat
        )
