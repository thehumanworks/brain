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

For an existing installation, read [the upgrade steps](#upgrading) first.

```sh
uv tool install --editable .         # from a checkout, with Python 3.14+
brain index                          # read available transcripts once
brain install --check                # show integration status without changing settings
```

`--check` exits 1 when setup is incomplete, including on a fresh installation.
`brain install` sets up background indexing and hooks for detected harnesses.
To select individual parts, use `--service`, `--claude`, `--codex` or `--pi`.
Review both hook commands in Codex with `/hooks`. If you use Home Manager,
follow its [setup guide](docs/setup.md#background-indexing-with-home-manager).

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
use the same journal and project root on the same machine. Back it up separately. Rebuilding
the index cannot recover checkpoints. Keep secrets out of both.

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

## Upgrading

1. If you used GitHub Copilot, run `brain uninstall --copilot` with the old binary
   first. Alternatively remove only the Brain entry from `$COPILOT_HOME/hooks/brain.json`
   (default `~/.copilot/hooks/brain.json`). Existing history remains available in
   unfiltered search and `show`.
2. Stop old writers. Back up the index and its separate task journal.
   Upgrade the watcher and CLI together. Run `brain index` once. Format 4 checks
   available original transcripts and can take longer on that first pass.
   Older binaries cannot open the upgraded index.
3. Restart the updated watcher. Refresh the hooks for the harnesses you use with
   `brain install --claude --codex --pi` or your Home Manager configuration.
   Confirm with `brain install --check` and review new Codex hooks in `/hooks`.

## What it reads

| Agent | Transcripts | Moved with |
|---|---|---|
| Claude Code | `~/.claude/projects/*/*.jsonl`, plus `*/subagents/` | `CLAUDE_CONFIG_DIR` |
| Codex | `~/.codex/sessions/`, `~/.codex/archived_sessions/` (`.jsonl` and `.jsonl.zst`) | `CODEX_HOME` |
| Pi | `~/.pi/agent/sessions/`, `~/.pi/agent/bots/*/sessions/` | `PI_CODING_AGENT_DIR` |

The archive can contain prompts, replies, thinking, calls and tool output. Brain clips
long messages. Codex's encrypted reasoning and its repeated system prompt are
skipped. The index lives at `~/.local/share/brain/index.db` (`BRAIN_DB` or `--db` to move it)
and can be rebuilt from the transcripts that remain on disk.

## How it keeps up

`brain watch` polls for complete lines. Restarting resumes from committed offsets.
Format 2 and 3 upgrades preserve message IDs and text. Missing original records,
mixed tool content and detected gaps can limit automatic recall while leaving
history searchable. See [maintenance and recovery](docs/history.md#index-maintenance).

## Development

Run `nix develop` for the pinned environment. Use `nix fmt` and `nix flake check`
to verify the package, CLI and Home Manager module. Nix needs new files tracked by Git.
It builds checks for the current architecture. Use a matching builder to test another.
The flake pins nixpkgs and Home Manager. To update deliberately run
`nix flake update nixpkgs home-manager` and repeat the checks.

Run the Python suite directly with uv.

```sh
uv run --locked --extra test python -m unittest discover -s tests -v
```

The suite uses temporary indexes. It exercises the SDK, command line, SQLite FTS5,
zstd, competing writers and the terminal browser. Install Node 22.6+ to include
the Pi extension test. See [contracts and verification](docs/contracts.md).
