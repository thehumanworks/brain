"""Local task handoffs and conversation search across Claude Code, Codex and Pi.

This package is the SDK; the `brain` command (`brain.cli`) is built on it. Importing `brain`
loads neither the command line nor its terminal UI.

    from brain import Brain

    with Brain() as brain:  # the index the `brain` command uses
        brain.index()  # add what the agents wrote since the last run
        for hit in brain.search("rate limiting", agent="codex", since="7d"):
            print(hit.title, hit.snippet)
            for message in brain.messages(hit, at=hit.id, context=2, tools=False):
                print(message.role, message.text)
"""

from brain.api import Brain, SessionRef, Since, handovers, project_root
from brain.brief import current_sessions
from brain.checkpoints import Checkpoint, CheckpointConflict, Checkpoints
from brain.db import VERSION as INDEX_FORMAT, default_path, index_format
from brain.errors import AmbiguousSession, BrainError, IndexFormatError, MessageNotFound, SessionNotFound
from brain.models import (AgentStats, Brief, Commit, Hit, IndexResult, Message, MessagePage,
                          Session, Stats)
from brain.query import parse_since, short_id
from brain.retrieval import ReplyMatch, TaskMatch, open_reference, recall
from brain.sources import AGENTS

__all__ = [
    "AGENTS",
    "INDEX_FORMAT",
    "AgentStats",
    "AmbiguousSession",
    "Brain",
    "BrainError",
    "Brief",
    "Checkpoint",
    "CheckpointConflict",
    "Checkpoints",
    "Commit",
    "Hit",
    "IndexFormatError",
    "IndexResult",
    "Message",
    "MessageNotFound",
    "MessagePage",
    "ReplyMatch",
    "Session",
    "SessionNotFound",
    "SessionRef",
    "Since",
    "Stats",
    "TaskMatch",
    "current_sessions",
    "default_path",
    "handovers",
    "index_format",
    "open_reference",
    "parse_since",
    "project_root",
    "recall",
    "short_id",
]
