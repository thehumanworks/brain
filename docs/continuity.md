# Checking session continuity

The test is whether the recipient can verify the correct work and recognize
when to stop. A recent reply from the right directory can still be obsolete.

## Repeatable checks

From a development shell run `scripts/check`. It checks formatting, Clippy,
the Rust suite, the Pi callbacks and the TLA+ model. The first formal run
downloads a pinned, checksum-verified TLC jar. See [Contributing](../CONTRIBUTING.md)
for prerequisites and the pre-commit hook.

| Check | What would fail |
|---|---|
| [Journal tests](../src/journal/tests.rs) | Old SQLite rows are lost, stale writers win, a task reopens, or a second edit to a dirty file goes undetected. |
| [Store tests](../src/store.rs) | A read creates an archive, an upgrade clobbers a snapshot or an incompatible journal gets migrated. |
| [Project tests](../src/project.rs) | A stale worktree pointer links projects or inherited Git variables redirect a check. |
| [Turn tests](../src/handoff/tests.rs) | An old reply wins over a correction, two readers consume the same offer, an expired draft revives an action, a late completion drops a pending request, the history loses the first request or credits a reply to the wrong session, or Brain opens a client's session file. |
| [Installer tests](../tests/install.rs) | Install, check or removal rewrites unrelated settings, edited files or custom database pins. |
| [Policy tests](../tests/policy.rs) | The [contract](contracts.md) differs from the code that uses it, or a checked clause names no test. |
| [Pi callback tests](../tests/pi-hook.mjs) | A retry ends too early, a queued instruction gets lost or the extension responds to its own output. |
| [Tool hook tests](../tests/trail.rs) | A hook on a tool call prints, fails, waits for the journal, or stores output or a guessed result. |
| [CLI replays](../tests/transfer.rs) | An actual command returns the wrong handover, a stale next step, an out-of-scope result, a record without the first request or a session file's path where nobody asked for it. |

The journal and event tests include property-based histories. Tests also
exercise real SQLite transactions, Git worktrees, a legacy SQL fixture and
racing threads. The journal's append guard is separate from its handover
version. A correction can arrive with no new checkpoint or Git change.

### Six directions × six scenarios

Each row runs all six cases in the compiled CLI replay test.

| Send | Receive | Cases |
|---|---|---|
| Claude Code | Codex | 1–6 |
| Claude Code | Pi | 1–6 |
| Codex | Claude Code | 1–6 |
| Codex | Pi | 1–6 |
| Pi | Claude Code | 1–6 |
| Pi | Codex | 1–6 |

1. Open a named checkpoint after verifying the receiving session.
2. Detect a different uncommitted file in a linked worktree.
3. Reject context from another repository with the same name.
4. Preserve a correction when the source disappears before answering.
5. Recover the exact task after a newer, unrelated documentation chat.
6. Ask for a choice when generic continuation could mean either task.

Claude Code and Codex replays call the command from their installed hook
configuration. Pi replays exercise the extension's stdin protocol. The
callback test and interactive suite also run the extension itself.

## Test actual clients

Use [the Linux client suite](../tests/clients/README.md) to run all three
interactive clients in disposable profiles with a loopback-only provider.

```sh
cargo build --release --locked
BRAIN_BIN="$PWD/target/release/brain" scripts/test-clients
```

The suite runs the six ordinary transfers above through real client shells.
In two
more, the user picks a task from a menu and the work lands on it.
It also verifies that three batch modes leave no new notes, that a real edit
and real commands of each client reach the timeline, and that a killed source
process preserves its unanswered correction and the command it was running. After
the trail of a session is deleted, the history still names a real edit and a real command. In
three of the transfers the project lets Brain record session files, and the
suite checks that the client's file is where Brain says. The test provider
scripts the tool decision. The suite does not measure how often a model will
choose the right action or how much time users will save.

[The handover evaluation](../eval/README.md) asks a real model what it knows after a transfer.

## Check the protocol

[Handover.tla](../formal/Handover.tla) models two writers, two request
generations and two readers of one offered reference. `scripts/formal`
checks nine safety invariants and then removes individual safeguards to
require counterexamples. Use `scripts/formal --traces` to inspect them.

[Model assumptions and mapping](../formal/README.md) explain the scope. This
is bounded model checking. The protocol assumes correct event identity and
serialized transactions. The Rust code, client delivery and filesystem are
tested separately.

## Measure overhead

```sh
cargo build --release --locked
node scripts/bench.mjs
```

The benchmark creates a temporary Git project with one small named file.
It times 60 fresh processes per operation after three warmups. `request` is a
prompt that saves a note. `PreToolUse` and `PostToolUse` are the hooks that run
on every tool call. It checks each
lookup, then prints the median and p95 in milliseconds. The filesystem cache
is warm. Model latency, client startup, sandbox approvals and user time are
excluded. It never reads your agent history.
