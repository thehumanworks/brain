# Brain

Continue a task in **Claude Code, Codex or Pi** on the same machine. Leave a
session halfway through a fix, open another agent in that project, then type
`continue`. The new agent can recover the latest request even if the previous
agent never answered.

```text
Claude Code                     Brain                         Codex
“Check the retry timer”   →    Save the request
“Added a failing test”    →    Record the answer
“Stop rollout”            →    Invalidate the old step
   [session killed]                                         “Continue”
                               Check project and files   →   Review “Stop rollout”
```

Brain is a Rust binary with bundled SQLite. Automatic capture is per project.
No watcher, model calls, history indexing or network service. Opening a note in
a harness shares its contents with that agent and potentially its model provider.

## Get started

From a checkout of this branch, install with Rust 1.91+ and a C compiler, or
use [Nix](docs/setup.md#nix). Install Git for commit and worktree checks.

```sh
cargo install --locked --path .
brain --version
```

In a project you trust, select the clients you actually use.

```sh
brain install --claude --codex --pi --here
brain install --check --claude --codex --pi --here
```

Restart the clients and review new Codex commands with `/hooks`. The installer
leaves trust decisions to you. For every additional project, run
`brain install --here` from that project. A Codex shell with a read-only home
may need [one-time approval for the lookup](docs/setup.md#codex-access).

**Coming from the Python release?** Read the [migration steps](docs/setup.md#upgrade-from-python)
before replacing an existing installation. You can keep your old archive and
task journal.

## What to expect

| What you do | What Brain does |
| --- | --- |
| Start a fresh session with “Continue” | Offers a single-use lookup for the current project. Multiple tasks produce a choice. |
| Say “Resume task retries” | Selects that exact task. A missing task never falls back to another one. |
| Start unrelated work | Keeps previous context out of the prompt. Saves your new request locally if capture is enabled. |
| Switch to a linked worktree | Checks the receiving HEAD and the files named in the checkpoint. |
| Interrupt a turn or change your mind | Preserves the latest captured request. Withholds a superseded next step. |

The agent still needs to open the lookup. The hook itself sends a fixed hint
with a generated reference, and once per session a reminder to checkpoint
unfinished work. No saved conversation is inserted as an instruction.
If a lookup is missed, inspect `brain resume` directly.

## Four commands

| Command | Purpose |
| --- | --- |
| `brain` or `brain resume` | List the project's open tasks and recent recovery notes. |
| `brain checkpoint ID` | Save a milestone, blocker or verified completion. A completed task leaves the list. |
| `brain install` | Set up detected clients. Use `--here` for project enrollment. |
| `brain uninstall` | Remove owned integrations. Use `--here` to disable a project's capture. |

### Try a handover without installing hooks

Run these commands in a Git checkout with a committed README.

```sh
brain checkpoint setup --goal "Verify the install guide" \
  --progress "Checked the prerequisites" --next "Try a clean installation" \
  --file README.md
brain resume setup
brain resume setup --json
brain resume setup --markdown > HANDOFF.md
```

The export is a plain text file that works without Brain. Inspect it before
sharing or committing. To finish the task once the check actually passes,
supply evidence and the revision you read.

```sh
brain checkpoint setup --expect 1 --status done \
  --progress "Verified setup" --evidence "Install and version check passed"
```

### For agents

The installer includes two skills, [brain-resume](skills/brain-resume/SKILL.md)
and [brain-checkpoint](skills/brain-checkpoint/SKILL.md). Use
`brain resume --current --json` to retrieve your active turn token. When
saving a milestone, pass it back with `--turn` to bind the checkpoint to
that exact request. Use `--expect` for updates. A new goal gets a new ID.

| JSON kind | What the receiving agent should do |
| --- | --- |
| `checkpoint` | Recheck the reported evidence before acting. |
| `draft` | Read the request and the prior agent's report. Decide which check to run. |
| `review` | Inspect the reason, current instructions and checkout. No actionable step is returned. |
| `choose` | Ask which task to resume. |
| `historical` | Inspect a pinned revision. It may be obsolete. |
| `null` | The lookup no longer applies. Never substitute the newest task. |

Run `brain COMMAND --help` for options or `brain --usage-spec` for the embedded
[Usage](https://usage.jdx.dev/) specification. `brain --policy` prints every
limit and promise as JSON.

## Limits and verification

Automatic notes expire after 24 hours. Named checkpoints persist. Only the
listed files are checked. Brain cannot guarantee delivery of a missing hook,
understand every change of intent or verify a previous agent's claims.

[Setup and rollback](docs/setup.md) · [Protocol and privacy](docs/contracts.md) ·
[Testing and formal checks](docs/continuity.md) · [Contributing](CONTRIBUTING.md)
