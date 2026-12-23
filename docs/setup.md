# Installation and migration

Brain runs on Linux and macOS. It uses one local SQLite journal per configured
database path. Git is needed to verify HEAD and linked worktrees. The Pi
extension runs inside Pi. No Python runtime, model credentials or server are
needed by Brain.

## Install

With [mise](https://mise.jdx.dev/) active in your shell, install Brain
globally from GitHub Releases on x86-64 or ARM64.

```sh
mise use -g github:thehumanworks/brain
brain --version
```

With Rust 1.91+ and a C compiler, run `cargo install --locked brain-cli`
from crates.io or `cargo install --locked --path .` from this checkout.
Both install the `brain` executable.

Client hooks record the path to the executable. After upgrading Brain with
mise or moving the binary, rerun `brain install` with the same client flags
and restart those clients before removing the old version.

| Goal | Command |
|---|---|
| Detect existing client folders and install adapters | `brain install` |
| Set up only Claude Code and Pi | `brain install --claude --pi` |
| Also opt this project into capture | `brain install --claude --pi --here` |
| Enroll another project without changing adapters | `brain install --here` |
| Inspect installation and project enrollment | `brain install --check --claude --pi --here` |
| Also let agents find this project's [session files](../README.md#let-agents-find-the-full-session-file) | `brain install --here --transcripts` |
| Stop that and erase the recorded paths, but keep capture | `brain uninstall --here --transcripts` |
| Revoke capture and discard this project's automatic notes | `brain uninstall --here` |
| Remove all three clients' managed entries | `brain uninstall --claude --codex --pi` |

Adapter installation and project enrollment are independent. Uninstalling
adapters leaves existing enrollment choices and journals in place. Use
`--here` before removing the package if you also want to revoke capture.
An explicit check returns nonzero on missing or incompatible setup.
`--quiet` suppresses unchanged adapter messages.

## Files

| Client | Default hook or extension | Override |
|---|---|---|
| Claude Code | `~/.claude/settings.json` | `CLAUDE_CONFIG_DIR` |
| Codex | `~/.codex/hooks.json` | `CODEX_HOME` |
| Pi | `~/.pi/agent/extensions/brain-brief.ts` | `PI_CODING_AGENT_DIR` |

Each selected client receives `skills/brain-resume/SKILL.md` and
`skills/brain-checkpoint/SKILL.md` below its own configuration directory.
The installer merges known hooks, preserves unrelated entries and leaves
customized skills and extension files alone. If a file is read-only or linked,
manage it at its source. Check any warnings before restarting clients. A
partial install can be retried. One file is replaced at a time.

The journal defaults to `$XDG_DATA_HOME/brain/index.db.tasks`, normally
`~/.local/share/brain/index.db.tasks`. The legacy basename is intentional.
Brain never creates the transcript index. Set `BRAIN_DB` or use `--db`
with the **base path**. A suffix of `.tasks` is added. Keep this location
private, outside repositories and on a local filesystem.

```sh
export BRAIN_DB="$HOME/.local/share/brain/work.db"
brain install --claude --codex --pi --here
brain resume --json
```

Commands and file names of a session are in a private file beside the journal,
named `index.db.tasks.trail-…`. Brain removes it with the notes it belongs to.
`brain uninstall --here` removes those of the project.

The turns of each task are in a file named `index.db.tasks.history-…`, with an older
half that ends in `.old`. Both together take up to about 1 MiB. They follow the
same rules. You can delete such a file at any time. Brain then shows the turns that the
journal has.

An explicit path is pinned in newly installed adapters. Existing custom pins
are retained when no override is supplied. Use the same base path for the
CLI, enrollment and all participating clients. Never put credentials in file
names.

Two kinds of empty file can appear beside the journal. `.tasks.gap-…` marks a
missed event. `.tasks.transcripts-…` marks a project that may record where the
clients keep their session files. Use the commands above to change either.

To suspend capture in a process, set `BRAIN_NO_CAPTURE=1` before
starting that client. A session outside capture cannot invalidate older notes.

## Codex access

Check the commands in `/hooks` after installation. A successful `install --check`
verifies the files on disk. Only the client can confirm approval. If hooks
are disabled, enable them in Codex before installing. Brain never sets trust
hashes or changes sandbox policy.

Version 0.4.0 installed four hooks. There are now two more, `PreToolUse` and
`PostToolUse`, which record commands and edited files. Run `brain install --codex`
and approve them in `/hooks`. The four others keep their place and their
approval. Until you approve the new ones, everything else works as before.

Version 0.6.0 adds no hook, so there is nothing new to approve. Run
`brain install` to update the two skills. It reads journals of 0.4.0 and 0.5.0
as they are, and those versions can still use a journal it has written. They do not
know the history files, and 0.4.0 drops the turns of a task that it changes.
To go back to one of them, see [Roll back](#roll-back).

A one-use lookup rechecks the saved reference and writes its consumption
to SQLite. The default workspace-write sandbox can read a home-directory
journal but may decline the write. Ask for **one-time approval of the exact
lookup**. A failed write cannot consume the reference. You can also inspect
the task with `brain resume ID --json` without claiming a reference.

For hands-off opens, you may explicitly allow the dedicated Brain data
directory in your own Codex sandbox settings. Use a private directory with
no unrelated data. Granting this access also lets commands in that sandbox
modify the journal. Consider a separate base directory if you have a legacy
archive. Merge with any existing configuration and restart the client.

```toml
[sandbox_workspace_write]
writable_roots = ["/absolute/path/to/private/brain-directory"]
```

## Upgrade from Python

1. Record `brain --version`, the location of the old executable and any database
   overrides. Save your harness settings, Pi extension and Nix lock or package
   pin. For a full rollback, make a private SQLite backup of the archive and
   journal using the SQLite backup API.
2. With the **old** CLI, run `brain service status`. If that installation
   manages the watcher, run `brain uninstall --service` before replacing the
   executable. When Home Manager owns it, remove the old service through
   Home Manager. The Rust CLI never starts or removes system services.
3. Install the new binary. Confirm `brain --version` and the executable on
   PATH. Run `brain install --claude --codex --pi` for the clients you use.
   Review the changes. Exact old hook templates are upgraded. Do not leave
   both configurations active.
4. Inspect `brain resume --json`. In each desired project, run
   `brain install --here` and verify it with `brain install --check --here`.
   New journals are private. An existing journal with group or other access
   needs its permissions restricted before capture can be enabled.
5. On the first write to a recognized 0.3 journal, Brain creates a private
   `.tasks.before-0.4` SQLite snapshot beside it. Existing revision rows stay
   intact. New metadata uses separate tables. Legacy revisions have no known
   captured turn. Inspect them explicitly, then save a current revision after
   checking the task. A 0.2 installation can start with an empty journal.

The earlier search index, logs and transcripts remain untouched. Keep a
pinned copy of [0.3.1](https://github.com/thehumanworks/brain/tree/f91e0f287c3d7c9b5e7442ae28af7105d0af5fb6)
for deliberate archive inspection. History search, indexing, the terminal
browser, service commands and self-update are absent from the Rust build.
Use your package manager for updates.

### Roll back

To go back to Brain 0.5.0, run `brain uninstall --claude --codex --pi` with the current version before
you replace it, and `brain install` with 0.5.0 afterwards. 0.5.0 does not know the
newer skills and the newer Pi extension. It refuses to replace them, and its own
`brain uninstall` leaves them where they are. The journal stays. A task that 0.5.0
completes leaves its history file behind, so run `brain uninstall --here` first in
projects whose history should go, or delete the files named
`index.db.tasks.history-…`.

To go back to Brain 0.4.0, run `brain uninstall` with the current version before
you replace it. The tool hooks call `brain _trail`, which 0.4.0 does not have. If
you skip this, every tool call in every client runs a hook command that fails
until you remove the hooks.
Then run `brain install` with 0.4.0. It reads the same journal. It leaves the
files named `.tasks.trail-…` alone, so run `brain uninstall --here` first in
projects whose recorded commands should go.

To go back to the Python release, do the following.

Export any work you need. Disable project capture and remove the selected
adapters using the Rust binary. Restore the previous package and its settings.
The old journal reader understands the original revision rows, including new
named saves. It will ignore the extra tables and cannot check later prompts.
Avoid running both writers at once. Restoring a prior snapshot loses newer
revisions, so compare and export before restoring any data.

## Nix

From this checkout use `nix build`, `nix run . -- --version` or
`nix profile install .`. Use a stable profile executable for hooks. Flake
outputs target x86-64 Linux, ARM Linux and supported Darwin platforms.

For Home Manager, pass the flake as `inputs.brain` and import its module.

```nix
{ inputs, ... }:
{
  imports = [ inputs.brain.homeManagerModules.default ];
  programs.brain = {
    enable = true;
    installHooks = true;
  };
}
```

The default installs only the package. Setting `installHooks` merges adapters
for selected or detected clients on activation. Project enrollment stays
explicit. The module still accepts legacy integration settings and warns
on an obsolete polling interval. It defines no watcher. Use
`programs.brain.environment` for absolute installer path overrides. These
values enter the Nix store. Keep secrets out and use the same paths at runtime.
Turning off hook installation leaves existing settings in place.

For a fully declarative Pi installation, the package supplies
`share/brain/pi/brain-brief.ts` and both skills under `share/brain/skills`.
Declare the links yourself if desired. Home Manager leaves an existing Pi
extension link into the Nix store under your control.
