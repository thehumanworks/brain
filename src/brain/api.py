"""`Brain`: the index, opened for scripting. The `brain` command is built on this class."""

import time
from collections.abc import Callable, Generator, Iterable, Iterator
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path

from brain import brief as briefmod, db as dbmod, indexer, query
from brain.errors import AmbiguousSession, SessionNotFound
from brain.models import (AgentStats, Brief, Hit, IndexResult, Message, MessagePage, Session,
                          Stats)
from brain.project import project_cwds, project_root

# Where a session can be given: a Session, a Hit, or an id as `Brain.session` takes it.
type SessionRef = Session | Hit | str
# A point in time: unix ms, a datetime, or `7d`, `12h`, `2w` or an ISO date.
type Since = int | datetime | str


def handovers(path: str | Path = ".", *, exclude: Iterable[str | None] = ()) -> list[Path]:
    """The handover files of `path`'s project, last written first: what earlier sessions left
    in `.agents/brain/<session id>.md` for the next one to start from, in the checkout `path` is
    in and in its main checkout. Left out are the file of the session this process runs in and
    of any session id in `exclude`. No index is needed."""
    return briefmod.handovers(path, [*filter(None, exclude), *briefmod.current_sessions()])


def since_ms(value: Since | None) -> int | None:
    if value is None or isinstance(value, int):
        return value
    if isinstance(value, datetime):
        return int(value.timestamp() * 1000)
    return query.parse_since(value)


class Brain:
    """Every Claude Code, Codex and Pi conversation on this machine, in one SQLite index.

    `path` defaults to $BRAIN_DB or ~/.local/share/brain/index.db, the `brain` command's own
    index. A writable index is created when missing. `readonly=True` opens an existing index
    without changing its contents. SQLite can create WAL and shared-memory files.
    `interrupt` is polled while a query runs; once it returns true,
    the query stops with `sqlite3.OperationalError`. Like the SQLite connection it holds (`db`,
    for SQL of your own), a Brain belongs to the thread that opened it.
    """

    def __init__(self, path: str | Path | None = None, *, readonly: bool = False,
                 timeout: float = 30, interrupt: Callable[[], bool] | None = None):
        self.path = Path(path) if path is not None else dbmod.default_path()
        self.db = dbmod.connect(self.path, readonly=readonly, timeout=timeout)
        if interrupt:
            self.db.set_progress_handler(lambda: int(bool(interrupt())), 1000)

    def close(self) -> None:
        self.db.close()

    def __enter__(self) -> "Brain":
        return self

    def __exit__(self, *exc) -> None:
        self.close()

    @contextmanager
    def snapshot(self) -> Generator[None]:
        """Read in one transaction, so a write in between can't make the parts disagree."""
        if self.db.in_transaction:
            yield
            return
        self.db.execute("BEGIN")
        try:
            yield
        finally:
            if self.db.in_transaction:
                self.db.execute("ROLLBACK")

    # --- Keeping it current -------------------------------------------------------------------

    def index(self, progress: Callable[[int, int, IndexResult], None] | None = None, *,
              recheck: bool = False) -> IndexResult:
        """Add new lines. With `recheck`, read every available file from the start without
        erasing the archive. `progress(done, total, result)` runs every 100 transcripts."""
        return indexer.index_all(self.db, progress, recheck=recheck)

    def watch(self, interval: float = 5) -> Iterator[IndexResult]:
        """Index now and every `interval` seconds from then on, yielding each run's result."""
        while True:
            result = self.index()
            yield result
            time.sleep(max(0.0, interval - result.seconds))

    # --- Reading ------------------------------------------------------------------------------

    def _scope(self, within: str | Path | None, project: str | None) -> list[str] | None:
        if within is None:
            return None
        if project is not None:
            raise ValueError("use either within or project")
        return project_cwds(self.db, project_root(within))

    def search(self, text: str, *, agent: str | None = None, project: str | None = None,
               within: str | Path | None = None, since: Since | None = None,
               role: str | None = None, limit: int = 20,
               per_session: int = 2, any_term: bool = False, raw: bool = False) -> list[Hit]:
        """Messages matching `text`, best first, at most `per_session` from each session.

        Every word must match (`any_term`: any of them), a "quoted phrase" matches as a whole,
        `prefix*` matches a prefix, and other punctuation is literal; `raw` hands `text` to
        SQLite FTS5 as it is. `project` is a literal directory substring. `within` scopes to
        the project containing a directory (mutually exclusive with `project`).
        `since` filters on the message's time and `role` is user, assistant, tool or system.
        """
        with self.snapshot():
            filters = query.Filters(agent, project, since_ms(since), role, self._scope(within, project))
            return query.search(self.db, text, filters, limit=limit, per_session=per_session,
                                raw=raw, any_term=any_term)

    def sessions(self, *, agent: str | None = None, project: str | None = None,
                 within: str | Path | None = None, since: Since | None = None, limit: int = 20,
                 subagents: bool = False) -> list[Session]:
        """The `limit` most recently updated sessions, with subagents only if asked for.
        `since` filters on when the session was last updated."""
        with self.snapshot():
            filters = query.Filters(agent, project, since_ms(since), cwds=self._scope(within, project))
            return query.sessions(self.db, filters, limit, subagents=subagents)

    def find_sessions(self, ref: str, *, agent: str | None = None) -> list[Session]:
        """Up to 10 matches, exact ids first, then prefixes and suffixes by recency."""
        return query.find_sessions(self.db, ref, agent)

    def session(self, ref: str, *, agent: str | None = None) -> Session:
        """Resolve an id or abbreviation. An exact id wins only if unique across agents."""
        found = self.find_sessions(ref, agent=agent)
        if not found:
            raise SessionNotFound(ref)
        if len(found) > 1 and (found[0].session_id != ref or found[1].session_id == ref):
            raise AmbiguousSession(ref, found)
        return found[0]

    def messages(self, session: SessionRef, *, at: int | None = None, context: int = 10,
                 tools: bool = True) -> list[Message]:
        """A session's messages in order. With `at` (a message id, such as `Hit.id`), only the
        `context` messages either side of it. `tools=False` leaves out tool calls and their
        results, other than `at` itself. Missing anchors raise MessageNotFound."""
        with self.snapshot():
            agent, session_id = self.locate(session)
            return query.page(self.db, agent, session_id, limit=None, anchor=at,
                              context=context, tools=tools, keep=at).messages

    def page(self, session: SessionRef, *, offset: int = 0, limit: int = 30,
             anchor: int | None = None, context: int = 5, tools: bool = True,
             keep: int | None = None) -> MessagePage:
        """`limit` of a session's messages from `offset`, and how many it has in all: for
        paging through long sessions. With `anchor` (a message id) the page starts `context`
        messages before it instead, which works even when `anchor` is hidden. `tools=False`
        leaves out tool calls and their results other than `keep`."""
        with self.snapshot():
            agent, session_id = self.locate(session)
            return query.page(self.db, agent, session_id, offset, limit, anchor, context,
                              tools, keep)

    def brief(self, session: SessionRef) -> Brief:
        """A session in a few lines: its prompts, the reply it ended on, and the files it
        changed and commits it made (that its project's repository has, if it still exists)."""
        if isinstance(session, Hit):
            session = self.session(session.session_id, agent=session.agent)
        elif isinstance(session, str):
            session = self.session(session)
        repo = project_root(session.cwd) if session.cwd and Path(session.cwd).is_dir() else None
        with self.snapshot():
            return briefmod.brief(self.db, session, repo)

    def recent_work(self, path: str | Path = ".", *, limit: int = 3,
                    exclude: Iterable[str | None] = ()) -> list[Brief]:
        """Briefs of the `limit` latest sessions in `path`'s project (`project_root`), newest
        first. Includes live Git worktrees and excludes nested repositories. Outside Git
        the directory must match exactly. Left out are
        subagents, Claude Code's copies of Pi sessions, reruns of a title already listed,
        sessions with nothing to report, the session this process runs in (as the agent's
        environment variables tell) and any session id in `exclude`."""
        excluded = [*filter(None, exclude), *briefmod.current_sessions()]
        with self.snapshot():
            return briefmod.recent(self.db, path, limit, excluded)

    def locate(self, session: SessionRef) -> tuple[str, str]:
        if isinstance(session, str):
            session = self.session(session)
        return session.agent, session.session_id

    def stats(self) -> Stats:
        """Sessions and messages per agent, and the index's size on disk."""
        agents = [AgentStats(**dict(row)) for row in self.db.execute(
            "SELECT agent, count(*) AS sessions, coalesce(sum(messages), 0) AS messages, "
            "min(started_at) AS first, max(updated_at) AS last FROM sessions GROUP BY agent"
        )]
        size = sum(p.stat().st_size for p in (self.path, Path(f"{self.path}-wal")) if p.exists())
        return Stats(self.path, size, agents)

    def verification_counts(self) -> tuple[int, int]:
        """Total sessions and those with incomplete or unverified transcript scans."""
        with self.snapshot():
            if self.db.execute("PRAGMA user_version").fetchone()[0] != dbmod.VERSION:
                total = self.db.execute("SELECT count(*) FROM sessions").fetchone()[0]
                return total, total
            total, unverified = self.db.execute(
                "SELECT count(*), count(*) FILTER (WHERE recall_state != 1) FROM sessions"
            ).fetchone()
            return total, unverified
