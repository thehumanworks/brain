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

SCHEMA = (
    """CREATE TABLE sessions (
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
    );""",
    """CREATE TABLE messages (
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
    );""",
    "CREATE INDEX messages_session ON messages (agent, session_id, ts, id);",
    """CREATE VIRTUAL TABLE messages_fts USING fts5(
        text, content = 'messages', content_rowid = 'id', tokenize = 'unicode61'
    );""",
    """CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
        INSERT INTO messages_fts (rowid, text) VALUES (new.id, new.text);
    END;""",
    """CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
        INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
    END;""",
    """
    -- How far each transcript has been read. `last_len` and `last_hash` fingerprint the line
    -- ending at `offset`, so a transcript rewritten underneath us is noticed and read again.
    CREATE TABLE checkpoints (
        key       TEXT PRIMARY KEY,
        path      TEXT NOT NULL,
        size      INTEGER NOT NULL,     -- -1 until the scan reaches EOF
        mtime_ns  INTEGER NOT NULL,
        offset    INTEGER NOT NULL,
        last_len  INTEGER NOT NULL,
        last_hash TEXT NOT NULL
    );""",
)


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
        db.execute("BEGIN")
        return _format(db, file) or None


def _format(db: sqlite3.Connection, path: Path) -> int:
    """Read the version and schema in the caller's transaction."""
    version = db.execute("PRAGMA user_version").fetchone()[0]
    objects = {name: kind for name, kind in db.execute("SELECT name, type FROM sqlite_schema")}
    if not version and not objects:
        return 0
    tables = ("sessions", "messages", "messages_fts", "checkpoints")
    if version <= 0 or any(objects.get(table) != "table" for table in tables):
        raise IndexFormatError(f"{path} is not a supported Brain index (format {version})")
    if version < VERSION:
        # Only this disposable offset table may be cleared on migration.
        columns = [row[1] for row in db.execute("PRAGMA table_info(checkpoints)")]
        if (columns != ["key", "path", "size", "mtime_ns", "offset", "last_len", "last_hash"]
                or any(objects.get(name) != "trigger" for name in ("messages_ai", "messages_ad"))):
            raise IndexFormatError(f"{path} has an unknown format {version} layout")
    return version


def _prepare(db: sqlite3.Connection, path: Path) -> None:
    with db:
        db.execute("BEGIN")
        if _format(db, path) == VERSION:
            return
    with db:
        # A creator or a different version could have won between transactions.
        db.execute("BEGIN IMMEDIATE")
        version = _format(db, path)
        if version > VERSION:
            raise IndexFormatError(f"{path} has index format {version}, this Brain expects {VERSION}")
        if version == VERSION:
            return
        if not version:
            # executescript would commit the transaction and release our lock.
            for statement in SCHEMA:
                db.execute(statement)
        else:
            with _backup(path, version):
                if version < 4:
                    db.execute("ALTER TABLE messages ADD COLUMN dialogue INTEGER")
                    db.execute("ALTER TABLE sessions ADD COLUMN recall_state INTEGER NOT NULL DEFAULT 0")
                else:
                    db.execute("UPDATE sessions SET recall_state = 0 WHERE recall_state = 1")
                db.execute("DELETE FROM checkpoints")  # scan offsets only, never the task journal
        db.execute(f"PRAGMA user_version = {VERSION}")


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
