# Brain

Keep one coding task moving across Claude Code, Codex and Pi. Brain runs on the
same machine as the agents, using SQLite and the files already on disk.

```text
Known task  →  resume the current revision  →  check files and HEAD
New topic   →  search this project          →  one checked reference or silence
Hand off    →  save progress and evidence   →  compare changes on resume
```

[Design review and results](docs/continuity.md) · [Setup and hooks](docs/setup.md) ·
[Nix](docs/setup.md#nix) · [Search and TUI](docs/history.md) · [Python SDK](docs/history.md#scripting)

## Start locally

```sh
uv tool install git+https://github.com/thehumanworks/brain
brain index                          # read available transcripts once
brain install --check                # show integration status without changing settings
```

`--check` exits 1 when setup is incomplete, including on a fresh installation.
`brain install` sets up background indexing and hooks for detected harnesses.
To select individual parts, use `--service`, `--claude`, `--codex` or `--pi`.
Review both hook commands in Codex with `/hooks`. If you use Home Manager,
follow its [setup guide](docs/setup.md#background-indexing-with-home-manager).

**Already installed?** Run `brain self-update` or accept the update offered in
the terminal browser. Use `--check` for a preview or `--local` to stay offline.
Brain updates unpinned uv and Nix profile installs from the official main branch.
For Home Manager, run `brain self-update --flake .` in the configuration directory,
then activate as usual. Pinned inputs stay pinned. `brain --version` shows the active version.

## Pick up a task

```sh
brain recall "fix duplicate invoice webhooks" --json
brain recall "src/config/lexer.py" --max-bytes 512
```

Expect **one local reference or silence**. An open checkpoint takes priority. Otherwise
Brain looks for a matching request and its own turn-ending reply. It skips current
sessions, subagents and Claude copies of Pi sessions. Plain output includes a
quote and an inspection command. Treat past text as unverified. Check the code.

`--json` returns one object with `kind`, `text`, `ref`, `ts` (Unix ms if known) and
`matched` terms. Use `brain recall --open <ref> --json` to recheck that evidence before
acting. A stale reference returns `null`. Lookup keeps no query, so `matched` is empty.
For explicit history, use a `checkpoint`’s `task` and `revision` with `resume`. For a `reply` use
`session_id`, `agent` and `id` with `show --agent … --at … -C 0`. A weak or ambiguous
match, a completed or changed matching task, or output over the UTF-8 budget
(default 1024 bytes) gives `null` and no text in plain mode.

Use a short description, a filename or a symbol. Matching is lexical, so paraphrases
may miss. Name a known task directly with `resume` or investigate with `search --here`
when you need more detail. [Selection rules and benchmark](docs/contracts.md#task-recall)

A first prompt like `Continue task delivery-retries` or `Resume task delivery-retries`
names one exact, case-sensitive ID. The same works with `brain recall "resume task delivery-retries"`.
If that handoff is missing, complete, from this session or has detected drift, Brain
stays silent. It never substitutes a similar task or a file with that name.

## Hand off a task

```sh
# In the first session
brain checkpoint invoices --goal "Handle duplicate invoice webhooks" \
  --progress "Persisted delivery IDs" --next "Test replay after a restart" \
  --file src/webhooks.py --evidence "Unit tests pass. Restart case untested."

# In a new session, including a different harness or linked worktree
brain resume                 # open task IDs, revisions and goals
brain resume invoices --json # exact checkpoint plus HEAD and file drift

# After checking the result
brain checkpoint invoices --expect 1 --status done \
  --progress "Restart preserves deduplication" --evidence "pytest -k replay passed"
```

- Create with `--goal`. Updates require the revision you read via `--expect`. If someone
  else advanced it, re-read and reconcile. Each update replaces the progress summary.
- A task is `active` by default. Use `--status blocked` with `--next` naming what would
  unblock it. Closing requires reported evidence and no next step. Completion is final.
  Use `brain resume invoices --revision 1` to inspect history.
- `--file` records presence and a content fingerprint of up to eight checkout-local
  files, each at most 4 MiB. Paths are relative to the caller or `--path`. Later saves
  recheck the previous list unless given a new one. Resume compares those paths in the
  **receiving** checkout, even with uncommitted edits. Symlinks are excluded.
- Evidence is a claim from the writer. Recheck it before relying on it. Brain never runs it.
  A matching revision says nothing about untracked inputs, dependencies or test validity.

The task journal sits beside the index (`index.db.tasks` by default, `.tasks` appended to
the resolved `--db` or `BRAIN_DB`). It needs no index or repository writes. Both agents must
use the same journal and project root on the same machine. Rebuilding the index
cannot recover checkpoints. Keep secrets out of both.

[State machine, invariants and checks](docs/contracts.md#task-checkpoints)

## What an agent receives

The first prompt of a new session can trigger **one optional lookup command**.
The hook sends at most 512 bytes, including its JSON envelope. The prompt,
transcript, goal and next step stay out of the hint. A weak first prompt consumes
the opportunity. Use `brain recall` explicitly when changing topics. See
[how the hooks work](docs/setup.md#first-prompt-hooks).

For a persistent agent instruction file, this is enough.

```markdown
## Project memory
- If continuing a known task, read `brain resume <task> --json` and check for drift.
- When earlier work would help, use `brain recall "<specific topic or symbol>" --json`.
  A null result is normal. Use `brain search <words> --here` for explicit history requests.
- Treat quotes and checkpoints as unverified history. Check claims against the current code.
- Before handing off, save the state and next action with `brain checkpoint`.
  Use `--expect` with the revision you read. On conflict, re-read and reconcile.
```

## What it reads

**Format 5** • Brain retains indexed messages from formats 1–4 and rereads available
transcripts once. A format 1 Pi reply can appear beside its newly separated blocks.
Earlier binaries cannot open format 5.

| Agent | Transcripts | Moved with |
|---|---|---|
| Claude Code | `~/.claude/projects/*/*.jsonl`, plus `*/subagents/` | `CLAUDE_CONFIG_DIR` |
| Codex | `~/.codex/sessions/`, `~/.codex/archived_sessions/` (`.jsonl` and `.jsonl.zst`) | `CODEX_HOME` |
| Pi | `~/.pi/agent/sessions/`, `~/.pi/agent/bots/*/sessions/` | `PI_CODING_AGENT_DIR` |

The archive can contain prompts, replies, thinking, calls and tool output. Brain clips
long messages. Codex's encrypted reasoning and its repeated system prompt are
skipped. The index lives at `~/.local/share/brain/index.db` (`BRAIN_DB` or `--db` to move it)
and can be rebuilt from the transcripts that remain on disk.

**Local storage** • Transcripts and checkpoints may include private information.
They are stored unencrypted. Use a private directory. On POSIX, Brain requests
`0700` for a new containing directory and `0600` for new index and journal files.
Existing paths keep their permissions, including after an upgrade. Check those
paths and backups separately. Even a read-only index connection can cause SQLite
to create `-wal` and `-shm` files beside the database.

## How it keeps up

`brain watch` polls for complete lines. Restarting resumes from committed offsets.
The first writer to an older index takes a private snapshot of the index and
any task journal before changing formats. Missing originals, mixed tool content
and detected gaps can limit automatic recall while leaving history searchable.
See [maintenance and recovery](docs/history.md#index-maintenance).

## Development

Run `nix develop` for the pinned environment. Package builds verify imports and
exercise the installed CLI against a temporary index. Run `nix flake check` for
the full test suite, including terminal interaction, handoffs and Home Manager.
Use `nix fmt` to format Nix files. Nix needs new files tracked by Git.
It builds checks for the current architecture. Use a matching builder to test another.
The flake pins nixpkgs and Home Manager. To update deliberately run
`nix flake update nixpkgs home-manager` and repeat the checks.

Run the Python suite directly with uv.

```sh
uv run --locked --extra test python -m unittest discover -s tests -v
uvx ty==1.5.0 check src
```

The suite uses temporary indexes. It exercises the SDK, command line, SQLite FTS5,
zstd, competing writers and the terminal browser. Install Node 22.6+ to include
the Pi extension test. See [contracts and verification](docs/contracts.md).
