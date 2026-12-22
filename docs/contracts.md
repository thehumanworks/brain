# How Brain decides what to bring forward

A project is the nearest Git checkout. Verified linked worktrees share a key
with their main checkout. Outside Git the exact canonical directory is the
project. A common name, remote or parent directory does not merge projects.
Claude Code sessions stay with the enrolled project they started in after a `cd`.

## Capture and delivery

| Harness | First prompt | End of a turn |
|---|---|---|
| [Claude Code](https://code.claude.com/docs/en/hooks) | `SessionStart`, `UserPromptSubmit` | Correlate `prompt_id` with `Stop`, `Interrupt` or `StopFailure`. Use the actual stop message. |
| [Codex](https://developers.openai.com/codex/hooks/) | `SessionStart`, `UserPromptSubmit` | Match `turn_id` to `Stop` or `Interrupt`. A missing reply stays unresolved. |
| [Pi](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md) | `session_start`, interactive `input`, `before_agent_start` | Correlate user and assistant messages through `message_end`. Publish at `agent_settled` after retries. |

Delivery is local. A fresh startup arms one implicit lookup. An unrelated first
prompt consumes that opportunity without adding saved context. Native resume, clear,
fork and compaction do not trigger an implicit lookup. A later explicit
`Resume task ID` is a deliberate choice.

1. A user submission advances the request generation before the agent answers.
   Only the latest matching callback can finish it. A turn that never finishes
   remains pending. There is no dependency on an exit hook.
2. Each session begins with an independent, replaceable note. An intentional
   checkpoint with a verified turn can promote it to a named task. Source IDs
   come from the native session environment or an explicit `--source`.
3. A new conversation can ask to continue. Brain checks an exact short phrase,
   including `continue` and `continue where I left off`. For a precise choice,
   use `Resume task ID`, `Continue task ID` or `brain resume ID`. Task IDs are
   case-sensitive. An unknown ID leaves the session on its current task. A longer message with extra constraints is ordinary input.
   Use a fresh session for a new topic. Brain cannot infer arbitrary task switches.
4. A lookup considers current, open handovers within this project. It excludes
   unrelated history and, unless named exactly, the same source session's work. A blocked or stale task still
   counts when deciding whether the choice is ambiguous. An exact unknown ID
   never falls back to a different one. A menu contains at most five entries.
5. The prompt hook emits at most 512 UTF-8 bytes, including the JSON envelope.
   It contains a generated reference and fixed instructions. Only opening a
   reference can bind the recipient. The client must permit that command.
6. `brain resume --open REF --json` rechecks the selection, revision, project,
   receiving files and current handover version. It rechecks journal state
   inside a write transaction and consumes the reference once. The recipient
   must expose its matching native session ID. If that ID is missing or
   ambiguous, use a manual task read. Treat a
   reference like private data. Someone with access to the journal already
   has the ability to read local notes.
7. A superseded, consumed or expired lookup yields `null`. The checked result
   fits in 1,024 UTF-8 bytes including the newline. If full evidence would not
   fit, the agent gets a review with `truncated` and no actionable step. Read
   `brain resume ID --json` explicitly for the full record.

The first captured prompt of a session also adds one fixed sentence asking the
agent to use the `brain-checkpoint` skill before it leaves unfinished, blocked or
unverified work, and to keep the task open if anything remains. Codex lists skills without their descriptions, so the skill alone
does not say when it applies. The sentence is repeated after a clear or a reported
compaction. It shares the 512-byte limit. If a lookup leaves no room, or the prompt
is long or has attachments, it waits for a later prompt. It is a request to the
agent and nothing enforces it.

There is no automatic execution of an old command. A user's current instruction
takes precedence. A report that a check passed is a claim to verify.

## What is saved

| Record | Lifetime | Purpose |
|---|---|---|
| `revisions` | Durable | Immutable named checkpoints shared with the Python 0.3 journal |
| `projects` | Until reconfigured | Opt-in state and local filesystem identity |
| `handoffs` | 24 hours for automatic prose | One current note and enough metadata to keep an obsolete step suppressed |
| `session_links` | 24 hours of inactivity for turn data | A text-free link to an open named task survives until closure or revocation, so a later correction still invalidates it. |

Automatic notes store at most 1 KiB each of request and reply. When a short
answer depends on an earlier request, Brain may keep one extra bounded request
and require review. A shortened reply sets `excerpts_only` and does not withdraw
the next step of a checkpoint saved for that turn. A shortened request does,
unless the session that received it made the save. The 24-hour lifetime is measured from the last update.
Reads omit expired prose. A bounded cleanup runs on writes, so old bytes can
remain on disk until the next activity. A metadata-only record preserves any
invalidation of a durable checkpoint. Offers expire after 15 minutes or on a
later submit or completion by the receiving session.

Brain skips recognized synthetic messages, nested agents, Claude SDK calls and
Pi batch sessions. Codex sends similar events for interactive and batch clients.
If supplied, the first metadata record under the configured Codex sessions
directory helps identify `codex exec`. Only the first line, up to 256 KiB,
is considered. The header format can change. No conversation index is built.
A missing or unfamiliar header may prevent detection. Use
`BRAIN_NO_CAPTURE=1` for unattended jobs and private sessions.

Automatic excerpts omit text with common credential shapes, such as
`DB_PASSWORD=`, `"apiKey":`, `--token VALUE`, provider key prefixes and URLs
with a password. The filter is imperfect. Avoid sensitive prompts in enrolled projects. Tool output and
attachments are excluded, but an assistant may repeat them in its reply.
Checkpoints, exported Markdown and text passed as command arguments are your
responsibility. Review the destination before opening context in another model.
SQLite is local plaintext. The journal is private by default on Unix.

## Writes and checks

- Create a named task with `--goal`. Its ID is 1–64 ASCII letters, numbers,
  periods, underscores or hyphens, starting with a letter or number. Use a new
  ID for a changed goal. Revisions start at 1.
- Updates compare `--expect` with the current revision under a SQLite write
  transaction. A mismatch fails. Read and reconcile changes first. Submitted
  progress replaces the previous summary. The old revision stays inspectable
  with `--revision`.
- Supply `--turn` from `resume --current --json` or a successful open to
  associate a revision with a captured request. A later submission invalidates
  the old token. Manual progress without a token cannot clear an uncovered
  request. An unlinked completion cannot discard an unresolved correction.
- An active or blocked task needs a next step or unblock condition. Completion
  needs evidence and no next step. Only an explicit save can mark work done.
  Completion is terminal and takes the task off the list. `brain resume` names
  tasks completed in the last week on stderr, and `brain resume ID` still reads them. A revision check protects a record, never the files.
- A checkpoint takes up to eight checkout-local file names, each at most 4 MiB.
  Omitting `--file` on an update inherits the previous set. Supplying it replaces
  the set. Missing files are valid observations. Symlinks, nested repositories,
  special files and paths outside the checkout are excluded. Brain stores the
  presence or 16-byte BLAKE2b fingerprint, never the file contents.
- Verify HEAD and named files in the receiving checkout. Unverified or changed
  state yields review. A manual read can show an unverified plan when evidence
  is missing. Automatic lookups withhold it. No check can guarantee that files
  stay unchanged after verification or that untracked dependencies are correct.

## Failure boundaries

Files are hashed before the journal is locked, so a large checkpoint does not
hold up other sessions. Git and SQLite waits are bounded on the hook path. The hook returns no context on
ordinary lookup failures. A detected failed capture attempts to write a text-free
gap marker beside the journal. Capture then pauses in that project, and
`brain resume` says so. Review the source and use `brain install --here`
to discard automatic state and clear that marker. An event that never reached
Brain, an unrecognizable payload or a completely unwritable disk may leave no
marker. In such cases, recheck the source directly.

A changed checkout identity prevents access through an old project key.
Choose a fresh database for a replacement project. The identity uses inodes,
which can be reused. Device numbers are ignored because they change across
reboots and remounts. Running `git init` in an enrolled directory keeps it. A path moved to a new location needs new enrollment.
Use Markdown for deliberate transfer between independent projects or machines.
