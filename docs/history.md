# Inspecting local history

Use [recall and checkpoints](../README.md) for a task handoff. Use the commands
below to investigate history deliberately. The archive may contain secrets,
old instructions, raw tool output and obsolete claims. Treat it as unverified.

## Searching

```sh
brain search rate limiting --here           # every word, only this project
brain search '"connection refused"' --since 7d
brain search 'deploy*' --agent codex --project api
brain search oomkilled --role tool          # only tool output
brain list                                  # the 20 most recent sessions (-n for more, --all for subagents)
brain show 3f2a91c0 --at 81234              # use the session and message IDs from search
brain show 3f2a91c0 --no-tools              # just the conversation
brain brief                                 # the latest sessions in this project, in brief
brain stats
```

To check evidence use `brain show <session> --agent <agent> --at <msg> -C 2`.
This returns the anchor and at most two messages per side. Even a tool call
hidden by `--no-tools` remains visible at the anchor. Missing or foreign anchors
fail without printing the transcript. For IDs shared by several agents use `--agent`.

Search, list, show and stats use a read-only index connection. Run `brain index`
once to create an index. Add `--json` to search, list, show or brief.
On search and list, `--here` limits results to the same [project](#briefs) as
the current checkout. Leave it off for the full archive. `--project` is a literal
substring filter useful for old paths.

Search accepts words, quoted phrases and `prefix*`. Quote a prefix against shell
expansion. `brain search foo.py` works. For a leading dash use
`brain search -- --force-with-lease`. `--any` allows a subset of the words.
`--raw` passes the expression to [SQLite FTS5](https://sqlite.org/fts5.html#full_text_query_syntax).
Results use BM25. Tool output and injected context rank below conversation text.

## Briefs

`brain brief [dir]` requests a chronological overview, normally three recent sessions.
Use `-n` to change the count. This is a manual read. The hooks never send this text.

| Field | How to read it |
| --- | --- |
| `handover` | Newest `.agents/brain/<session id>.md` path in this checkout or its main checkout. Symlinks and excluded session IDs are skipped. The pointer works without an index. Agents write these notes themselves. |
| Project scope | Nearest Git checkout including registered linked worktrees. Nested repositories stay separate. Outside Git and at home or above, only the exact directory qualifies. Look up missing paths and mixed-project sessions in unfiltered history. |
| Sessions | Skips subagents, current or excluded sessions, Claude copies of Pi sessions, earlier runs with the same title and sessions with nothing to report. |
| Outcome | Last turn-ending reply. Further work can leave a session unfinished. |
| Files | Inferred from edit and write tools and Codex patches. Shell edits may be missing. |
| Commits | Inferred from command output and quiet commit messages. Git can check known hashes when the repository is available. |

## Interactive browsing

Bare `brain` opens the same browser as `brain tui` when both streams are terminals.
Headless calls without a subcommand fail with guidance. The browser reads the index.
Run `brain index` first or keep `brain watch` running.

```sh
brain                                      # recent conversations, newest first
brain tui                                  # explicit interactive command
brain tui rate limiting --agent codex --project api --since 7d
brain --db /path/to/index.db tui
uvx git+https://github.com/thehumanworks/brain tui
nix run . -- tui
```

Submit a search with Enter, select a result and press Enter again to open the
matched message. Clear the query to see recent conversations. Project is a literal
path substring filter. Searches can find subagents. Include them in recent results
with `--all`. Search shows up to two hits per session. Conversation pages contain
30 messages. Each indexed message retains up to 65,536 characters plus an omission
marker when clipped.

| Key | Action |
|---|---|
| `Tab` / `Shift-Tab` | Move between search, project filter, and results/conversation. |
| `↑` / `↓`, `Page Up` / `Page Down` | Select results or scroll the conversation. |
| `/` in results | Focus the search field. |
| `Enter` | Submit a search/filter, or open the selected result. |
| `Esc` | Return to results, preserving the query and selection. In results, focus search. |
| `F2` | Cycle the agent filter through all, Claude, Codex and Pi. |
| `m` in results | Load another 100 results when more are available. |
| `F3` in the conversation | Hide/show tool calls and output. A matched tool message stays visible. |
| `F6` / `F7` in the conversation | Previous/next page of messages. |
| `F5` | Refresh from the index, including updates made by `brain watch`. |
| `Ctrl-Q` / `Ctrl-C` | Quit. |

F5 refreshes from SQLite. You can retry a missing or locked index. Database work
runs off the event loop. A late result cannot replace a newer search. The reader
neutralizes terminal control sequences. Only the browser imports
[prompt_toolkit](https://python-prompt-toolkit.readthedocs.io/).

## Scripting

The SDK needs only the Python standard library. Use a read-only connection when
investigating an existing index. `within="."` applies the same scope as `--here`.

```python
from brain import Brain, Checkpoints, open_reference, recall

match = recall("invoice webhooks", path=".")
if match is not None:
    current = open_reference(match.ref, path=".")
    if current is not None:
        print(current.text)

tasks = Checkpoints(".")
for task in tasks.latest():
    if task.status != "done":
        print(task.task, task.revision)

with Brain(readonly=True) as archive:
    for hit in archive.search("rate limiting", within=".", limit=5):
        for message in archive.messages(hit, at=hit.id, context=2, tools=False):
            print(message.role, message.text[:80])
```

`recall` returns a `TaskMatch`, `ReplyMatch` or `None`. Pass `db=path` and
`exclude=()` to select an index or omit sessions. CLI byte budgets apply at
serialization. Use `Checkpoints(".", db=path)` to select the corresponding journal.
Call `save(task, goal=..., progress=..., next_step=...)` to start and `resume(task)`
to check the recorded files. Pass `expect=` with the revision you read when saving
again. A stale revision raises `CheckpointConflict`. `latest()` includes completed
tasks and skips drift checks.

Scripts run separately from `uv tool install`. Use a temporary environment or
[inline script metadata](https://docs.astral.sh/uv/guides/scripts/).

```sh
uv run --with git+https://github.com/thehumanworks/brain script.py
uv run --with-editable ~/brain script.py   # a local checkout, as it is now
```

```python
# /// script
# requires-python = ">=3.14"
# dependencies = ["brain @ git+https://github.com/thehumanworks/brain"]
# ///
```

| `Brain` method | Returns | Command |
|---|---|---|
| `index(progress=None, *, recheck=False)` | `IndexResult` | `brain index` |
| `watch(interval=5)` | an endless iterator of `IndexResult`, one per run | `brain watch` |
| `search(text, agent=, project=, within=, since=, role=, limit=20, per_session=2, any_term=False, raw=False)` | `list[Hit]` | `brain search` |
| `sessions(agent=, project=, within=, since=, limit=20, subagents=False)` | `list[Session]` | `brain list` |
| `session(ref, agent=)`, `find_sessions(ref, agent=)` | `Session`, `list[Session]` | `brain show <session>` |
| `messages(session, at=None, context=10, tools=True)` | `list[Message]` | `brain show` |
| `page(session, offset=0, limit=30, anchor=None, context=5, tools=True, keep=None)` | `MessagePage` | the `brain tui` reader |
| `recent_work(path=".", limit=3, exclude=())` | `list[Brief]` | `brain brief` |
| `brief(session)` | `Brief` | |
| `stats()` | `Stats` | `brain stats` |

- `brain.handovers(path=".", exclude=())` lists Markdown pointers, newest first.
  No index is required.
- `since` accepts a duration, ISO date, `datetime` or Unix milliseconds.
  A session reference can be a `Session`, `Hit` or ID. Results use frozen dataclasses.
- Each `Brain` belongs to its opening thread and exposes a `db` connection.
  Read-only connections leave index contents unchanged. SQLite can create WAL
  and shared-memory files alongside the index.
- `SessionNotFound`, `AmbiguousSession` (with `.matches`), `MessageNotFound` and
  `IndexFormatError` derive from `BrainError`. File and SQLite errors propagate.

## Index maintenance

The watcher polls every five seconds by default. Each transcript has a durable
offset in decompressed bytes and a fingerprint of the last complete line. Brain
skips unchanged stamps, waits for a newline and rereads from zero when a checkpoint
no longer agrees. Codex compression and archival keep the same thread identity.
Time and content identify duplicate messages when timestamps are available.

Malformed records can be skipped. `IndexResult.errors` and stderr report counts
and the first bad byte offset without including the payload. `brain index --recheck`
rereads available files even if their size and timestamps are unchanged. Use it after
a missed rewrite. Rechecks retain historical rows. A known gap still excludes
that session from automatic recall.

A deleted transcript leaves its indexed history behind. Rebuilding from scratch
can recover only files that remain. Checkpoints live in a separate task journal.

Before a format change Brain saves checked copies of the index and any journal in
a private `<index>.v<old>-<suffix>/` directory alongside the index. Keep space
for these copies and a full scan. The snapshots contain the same sensitive history.
A failed backup leaves the old format in place. Each store has its own transaction.
[Format 5](https://github.com/thehumanworks/brain/pull/25) keeps the original
message IDs and text, then checks available transcripts for missed prompts and
out-of-order replies. Only verified sessions can supply automatic replies.
See [recovery](contracts.md#transcript-recovery) and [eligibility](contracts.md#dialogue-eligibility).
