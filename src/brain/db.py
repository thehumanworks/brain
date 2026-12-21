"""The local index: one SQLite file with a full-text index over every message."""

import os
import sqlite3
from pathlib import Path

from brain.errors import IndexFormatError
from brain.sources import pi_paths

# 2 split Pi replies into blocks. 3 reserves size = -1 for unfinished scans.
# 4 tracks whether original records support use as dialogue.
VERSION = 4

SCHEMA = """
CREATE TABLE IF NOT EXISTS sessions (
    agent        TEXT NOT NULL,
    session_id   TEXT NOT NULL,
    parent_id    TEXT,              -- the session that spawned this one (subagents)
    path         TEXT NOT NULL,     -- the transcript it was read from
    cwd          TEXT,
    title        TEXT,              -- set by the agent
    custom_title TEXT,              -- set by the user, wins over title
    started_at   INTEGER,           -- unix ms
    updated_at   INTEGER,
    messages     INTEGER NOT NULL DEFAULT 0,
    recall_state INTEGER NOT NULL DEFAULT 0, -- 0 unknown or scanning, 1 complete, -1 known gap
    PRIMARY KEY (agent, session_id)
);

CREATE TABLE IF NOT EXISTS messages (
    id         INTEGER PRIMARY KEY,
    agent      TEXT NOT NULL,
    session_id TEXT NOT NULL,
    source_id  TEXT NOT NULL,       -- time and content hash; the line's id if it has no time
    ts         INTEGER,
    role       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    text       TEXT NOT NULL,
    dialogue   INTEGER,            -- null until classified from the original transcript
    UNIQUE (agent, session_id, source_id)
);
CREATE INDEX IF NOT EXISTS messages_session ON messages (agent, session_id, ts, id);

CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    text, content = 'messages', content_rowid = 'id', tokenize = 'unicode61'
);
CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts (rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;

-- How far each transcript has been read. `last_len` and `last_hash` fingerprint the line
-- ending at `offset`, so a transcript rewritten underneath us is noticed and read again.
CREATE TABLE IF NOT EXISTS checkpoints (
    key       TEXT PRIMARY KEY,
    path      TEXT NOT NULL,
    size      INTEGER NOT NULL,     -- -1 until the scan reaches EOF
    mtime_ns  INTEGER NOT NULL,
    offset    INTEGER NOT NULL,
    last_len  INTEGER NOT NULL,
    last_hash TEXT NOT NULL
);
"""


def default_path() -> Path:
    if env := os.environ.get("BRAIN_DB"):
        return Path(env)
    data = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local" / "share")
    return data / "brain" / "index.db"


def upgrade(db: sqlite3.Connection, version: int) -> None:
    """Bring an older index up to this format. From 1: Pi sessions are read again from their
    transcripts, so their replies split into blocks. Only those indexing will find again are: a
    session whose transcript is gone, or elsewhere, keeps the messages it has."""
    found = {str(p) for p in pi_paths()} if version == 1 else set()
    db.execute("BEGIN IMMEDIATE")
    try:
        version = db.execute("PRAGMA user_version").fetchone()[0]  # another writer may have won
        if version == 1:
            for session_id, path in db.execute(
                    "SELECT session_id, path FROM sessions WHERE agent = 'pi'").fetchall():
                if path in found:
                    db.execute("DELETE FROM messages WHERE agent = 'pi' AND session_id = ?",
                               (session_id,))
                    db.execute("UPDATE sessions SET messages = 0 WHERE agent = 'pi' AND session_id = ?",
                               (session_id,))
        if version in (1, 2, 3):
            # A stored 'text' row alone cannot distinguish a tool argument or
            # progress report from a final reply. Recheck original records once.
            db.execute("ALTER TABLE messages ADD COLUMN dialogue INTEGER")
            db.execute("ALTER TABLE sessions ADD COLUMN recall_state INTEGER NOT NULL DEFAULT 0")
            db.execute("DELETE FROM checkpoints")  # scan offsets only, never the task journal
            db.execute(f"PRAGMA user_version = {VERSION}")
        db.execute("COMMIT")
    except BaseException:
        db.execute("ROLLBACK")
        raise


def open_store(path: Path, *, readonly: bool, timeout: float) -> sqlite3.Connection:
    """Create private stores before SQLite can inherit a permissive default mode."""
    if not readonly and path == Path(":memory:"):
        db = sqlite3.connect(":memory:", timeout=timeout, isolation_level=None)
    else:
        path = path.resolve()
        if not readonly:
            path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            try:
                path.touch(mode=0o600, exist_ok=False)
            except FileExistsError:
                pass  # never change existing permissions or timestamps
        # Neither mode can recreate the file if it disappears before open.
        uri = path.as_uri() + ("?mode=ro" if readonly else "?mode=rw")
        db = sqlite3.connect(uri, uri=True, timeout=timeout, isolation_level=None)
    db.row_factory = sqlite3.Row
    return db


def connect(path: Path | None = None, *, readonly: bool = False,
            timeout: float = 30) -> sqlite3.Connection:
    """Open the index, creating or upgrading it only in writable mode. Read-only
    connections require an existing index and leave older formats unchanged."""
    path = path or default_path()
    db = open_store(path, readonly=readonly, timeout=timeout)
    try:
        if not readonly:
            db.execute("PRAGMA journal_mode = WAL")
            db.execute("PRAGMA synchronous = NORMAL")
        version = db.execute("PRAGMA user_version").fetchone()[0]
        if version == 0 and not readonly:
            db.executescript(f"BEGIN; {SCHEMA} PRAGMA user_version = {VERSION}; COMMIT;")
        elif version in (1, 2, 3):
            if not readonly:
                upgrade(db, version)
        elif version != VERSION:
            raise IndexFormatError(f"{path} has index format {version}, this brain expects "
                                   f"{VERSION}. Use a compatible brain or choose another --db.")
        return db
    except BaseException:
        db.close()
        raise
