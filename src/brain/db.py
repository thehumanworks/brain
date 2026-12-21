"""The local index: one SQLite file with a full-text index over every message."""

import os
import sqlite3
import tempfile
import time
from contextlib import closing, contextmanager
from pathlib import Path

from brain.errors import IndexFormatError

# 2 split Pi replies into blocks. 3 reserves size = -1 for unfinished scans.
# 4 tracks dialogue eligibility. 5 checks complete lines and the order of replayed keys.
VERSION = 5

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


def index_format(path: str | Path | None = None) -> int | None:
    """Read an existing index's format, including newer versions, without migrating it."""
    file = (Path(path) if path is not None else default_path()).resolve()
    try:
        if file.stat().st_size == 0:
            return None
    except FileNotFoundError:
        return None
    with closing(sqlite3.connect(file.as_uri() + "?mode=ro", uri=True, timeout=0.2)) as db:
        return _format(db, file) or None


def _format(db: sqlite3.Connection, path: Path) -> int:
    # Reject unrelated databases, including Brain's task journal, before
    # changing journal mode or treating user_version = 0 as a new index.
    db.execute("BEGIN")  # another creator cannot appear between these two reads
    version = db.execute("PRAGMA user_version").fetchone()[0]
    tables = {name for (name,) in db.execute("SELECT name FROM sqlite_schema WHERE type = 'table'")}
    db.execute("ROLLBACK")
    if not version and not tables:
        return 0
    if version <= 0 or not {"sessions", "messages", "messages_fts", "checkpoints"} <= tables:
        raise IndexFormatError(f"{path} is not a supported Brain index (format {version})")
    return version


def _prepare(db: sqlite3.Connection, path: Path) -> None:
    version = _format(db, path)
    if version > VERSION:
        raise IndexFormatError(f"{path} has index format {version}, this Brain expects {VERSION}")
    if not version:
        db.executescript(f"BEGIN IMMEDIATE; {SCHEMA} PRAGMA user_version = {VERSION}; COMMIT;")
    elif version < VERSION:
        upgrade(db, path)


def _wal(db: sqlite3.Connection, timeout: float) -> None:
    # SQLite can return BUSY immediately when two creators switch journal mode.
    stop = time.monotonic() + timeout
    while True:
        try:
            db.execute("PRAGMA journal_mode = WAL")
            return
        except sqlite3.OperationalError as exc:
            if exc.sqlite_errorcode != sqlite3.SQLITE_BUSY or time.monotonic() >= stop:
                raise
            time.sleep(0.01)


def _copy(source: Path, target: Path) -> None:
    """A committed SQLite snapshot includes pages still in the source's WAL."""
    target.touch(mode=0o600, exist_ok=False)
    with (closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as src,
          closing(sqlite3.connect(target)) as dst):
        src.execute("BEGIN")
        src.execute("SELECT name FROM sqlite_schema LIMIT 1").fetchone()
        src.backup(dst)
        dst.execute("PRAGMA journal_mode = DELETE")
        if dst.execute("PRAGMA quick_check").fetchone() != ("ok",):
            raise IndexFormatError(f"Backup check failed for {source}")


@contextmanager
def _backup(path: Path, version: int):
    """Publish the private snapshots after the edits succeed, before committing."""
    path = path.resolve()
    journal = Path(f"{path}.tasks")
    with tempfile.TemporaryDirectory(dir=path.parent, prefix=f"{path.name}.v{version}-",
                                     suffix=".partial") as tmp:
        stage = Path(tmp)
        _copy(path, stage / path.name)
        try:
            journal.stat()
        except FileNotFoundError:
            pass
        else:
            _copy(journal, stage / journal.name)
        yield
        stage.rename(stage.with_suffix(""))


def require_current(db: sqlite3.Connection) -> None:
    """An already running writer must not publish old offsets after an upgrade."""
    version = db.execute("PRAGMA user_version").fetchone()[0]
    if version != VERSION:
        raise IndexFormatError(f"Index changed to format {version}. Restart Brain.")


def upgrade(db: sqlite3.Connection, path: Path) -> None:
    """Preserve the archive, including unsplit Pi messages from format 1."""
    db.execute("BEGIN IMMEDIATE")
    try:
        version = db.execute("PRAGMA user_version").fetchone()[0]  # another writer may have won
        if version == VERSION:
            db.execute("ROLLBACK")
            return
        if not 1 <= version < VERSION:
            raise IndexFormatError(f"Cannot upgrade format {version}")
        with _backup(path, version):
            if version < 4:
                db.execute("ALTER TABLE messages ADD COLUMN dialogue INTEGER")
                db.execute("ALTER TABLE sessions ADD COLUMN recall_state INTEGER NOT NULL DEFAULT 0")
            else:
                # Require original evidence for every previously eligible session.
                db.execute("UPDATE sessions SET recall_state = 0 WHERE recall_state = 1")
            db.execute("DELETE FROM checkpoints")  # scan offsets only, never the task journal
            db.execute(f"PRAGMA user_version = {VERSION}")
        db.execute("COMMIT")
    except BaseException:
        if db.in_transaction:
            db.execute("ROLLBACK")
        raise


def connect(path: Path | None = None, *, readonly: bool = False,
            timeout: float = 30) -> sqlite3.Connection:
    """Open the index, creating it on first use and upgrading an older one. A read-only
    connection never writes, not even to create the index, so it fails unless the index exists;
    it reads an older format as it is, without enabling automatic transcript recall."""
    path = path or default_path()
    if readonly:
        db = sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True, timeout=timeout,
                             isolation_level=None)
    else:
        path.parent.mkdir(parents=True, exist_ok=True)
        db = sqlite3.connect(path, timeout=timeout, isolation_level=None)
    try:
        db.row_factory = sqlite3.Row
        if not readonly:
            _prepare(db, path)
            _wal(db, timeout)
            db.execute("PRAGMA synchronous = NORMAL")
        else:
            version = db.execute("PRAGMA user_version").fetchone()[0]
            if not 1 <= version <= VERSION:
                raise IndexFormatError(f"{path} has index format {version}, this Brain expects {VERSION}")
        return db
    except BaseException:
        db.close()
        raise
