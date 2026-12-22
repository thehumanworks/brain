# Installing Brain

Use [the agent guide](../README.md) for the handoff workflow.
Choose [uv](#uv), [Nix](#nix) or [Home Manager](#background-indexing-with-home-manager).
Then decide which [hooks](#first-prompt-hooks) to use.

## uv

Use [uv](https://docs.astral.sh/uv/getting-started/installation/) with Git. Brain
uses Python 3.14+ for zstd support. uv can download a suitable interpreter.

```sh
# Persistent install from a checkout or from GitHub
uv tool install --editable .
# or
uv tool install git+https://github.com/thehumanworks/brain
```

If the command is missing, run `uv tool update-shell` and open a new shell.

The terminal browser can offer `brain self-update` once a day. Set
`BRAIN_NO_UPDATE_CHECK=1` to disable offers. Agent hooks, background scans and
machine-readable commands never make this check.

### Run directly from GitHub with uvx

```sh
uvx git+https://github.com/thehumanworks/brain --help
uvx --python 3.14 git+https://github.com/thehumanworks/brain index
uvx git+https://github.com/thehumanworks/brain search rate limiting --here
uvx git+https://github.com/thehumanworks/brain watch --interval 30
uvx --refresh git+https://github.com/thehumanworks/brain --help
uvx --isolated git+https://github.com/thehumanworks/brain self-update  # older uv tool installs
uvx "git+https://github.com/thehumanworks/brain@<commit-or-tag>" --help
```

The index persists independently of the uvx cache. Use a persistent installation
for hooks and services. They record an executable path that must survive cache
cleanup and Nix garbage collection.

## Set up a watcher or hooks

```sh
brain install --check                  # inspect only
brain install --claude --codex --pi    # select the harnesses you use
brain install --service                # watcher only
brain install                          # watcher and detected harnesses
brain uninstall --pi                   # remove one integration
```

With no selectors, Brain skips harnesses without a configuration directory. You can
name several parts together. `--check` exits 1 for incomplete setup. `--quiet` reports
changes and failures. Repeating installation preserves unrelated settings. Reinstall
after moving the executable. If a file is read-only, the installer prints the entry
to merge by hand and continues with the other parts. `brain uninstall` takes the same
selectors. It leaves the index and task journal in place.

For a custom index put `--db /absolute/path/index.db` **before** `install`.
Use the same path for the CLI, watcher and hooks. The service carries over the
[transcript location variables](../README.md#what-it-reads) from the installing shell.

| Platform | Watcher | Logs |
| --- | --- | --- |
| macOS | `~/Library/LaunchAgents/local.brain.plist` | `~/Library/Logs/brain.log` |
| Linux and WSL with systemd | `~/.config/systemd/user/brain.service` | `journalctl --user -u brain` |

`brain service install` starts `brain watch` at login with low priority and restarts
it on failure. Inspect it with `brain service status` and remove it with
`brain service uninstall`. On WSL enable systemd in `/etc/wsl.conf`. For a foreground
watcher run `brain watch`. Home Manager users should manage the service declaratively.

## First-prompt hooks

Startup does not include past text. The first real user prompt can produce one
optional `brain recall --open <ref> --json` command. The hint fits in 512 bytes
and the checked lookup in 1024. The request, transcript, checkpoint text and
handover files stay out of the hint. A weak first prompt still uses the opportunity.
Use `brain recall` explicitly if you change tasks.

- [Claude Code](https://code.claude.com/docs/en/hooks) and
  [Codex](https://developers.openai.com/codex/hooks/) call `brain brief --hook`.
  `SessionStart` marks startup or clear. Resume and compaction clear the mark.
  `UserPromptSubmit` consumes it before lookup. An empty file under
  `$XDG_CACHE_HOME/brain/starts` (default `~/.cache/brain/starts`) records a digest
  of the index path and session ID in its filename. Marks expire after 24 hours.
  Recognized subagents, Claude SDK calls and Pi’s Claude bridge are skipped.
- [Pi](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/src/core/extensions/types.ts)
  keeps this flag in memory for fresh interactive sessions. Brain skips its
  hidden `brain-brief` message during indexing to prevent feedback.

Events reach Brain on stdin. Missing data, incompatible stores and failed lookups
give no context. See the [event contract](contracts.md#first-prompt-hooks).

`brain install` writes the full executable path. For a manual installation, merge
these entries into `~/.claude/settings.json` or `~/.codex/hooks.json`. Keep both events.
Codex also needs `hooks = true` under `[features]` in `config.toml`. Review both
hooks in Codex with `/hooks`.

```json
{
  "hooks": {
    "SessionStart": [
      { "hooks": [{ "type": "command", "command": "brain brief --hook", "timeout": 5 }] }
    ],
    "UserPromptSubmit": [
      { "hooks": [{ "type": "command", "command": "brain brief --hook", "timeout": 5 }] }
    ]
  }
}
```

For Pi, use `brain install --pi` or link the [bundled extension](../integrations/pi/brain-brief.ts)
into `~/.pi/agent/extensions/`.

## Nix

The flake ships packages for Apple Silicon (`aarch64-darwin`) and Linux
(`x86_64-linux` and `aarch64-linux`). On Intel Macs the Home Manager module
uses the host’s nixpkgs if it still supports `x86_64-darwin` and Python 3.14
(evaluated with 26.05). Enable `nix-command` and `flakes`.
On NixOS use `nix.settings.experimental-features = [ "nix-command" "flakes" ];`.

### Run or install

```sh
# From a checkout:
nix run . -- --help
nix run . -- index
nix build .                         # result/bin/brain

# Directly from GitHub:
nix run github:thehumanworks/brain -- search rate limiting
nix profile add github:thehumanworks/brain
```

The default package and app each have a `brain` alias. `nix shell .` puts the
packaged command on PATH temporarily. `nix profile add .` installs a local checkout.
The package supplies its own Python and dependencies.

### Home Manager, nix-darwin or NixOS

Add this input to your configuration’s `flake.nix`.

```nix
inputs.brain.url = "github:thehumanworks/brain";
```

From the configuration directory, `brain self-update --flake .` updates the local
lock for a single unpinned Brain input. Add `--check` to preview. With an older CLI,
use `nix flake update brain` (replace `brain` with your input name).
`--flake` takes the local configuration directory. A GitHub URL points Nix at a
read-only checkout. Activate the configuration as usual, then check `brain --version`.

Pass `inputs` via `extraSpecialArgs = { inherit inputs; };` in standalone Home Manager,
`specialArgs = { inherit inputs; };` in NixOS or nix-darwin, or `home-manager.extraSpecialArgs`
in Home Manager inside either. For a package-only installation on a flake target use this Home Manager module.

```nix
{ inputs, pkgs, ... }:
{
  home.packages = [ inputs.brain.packages.${pkgs.stdenv.hostPlatform.system}.default ];
}
```

For a system-wide NixOS installation use this module.

```nix
{ inputs, pkgs, ... }:
{
  environment.systemPackages = [ inputs.brain.packages.${pkgs.stdenv.hostPlatform.system}.default ];
}
```

Flake packages use the repository’s pinned nixpkgs. To share your own compatible
revision set `inputs.brain.inputs.nixpkgs.follows = "nixpkgs";`. It must supply
`python314Packages` and the APIs used by the flake.

### Background indexing with Home Manager

Import `homeManagerModules.default` (alias `homeManagerModules.brain`) in the
Home Manager user configuration. Replace any hand-written watcher. If you used
`brain service install`, run `brain service uninstall` before switching.

```nix
{ inputs, ... }:
{
  imports = [ inputs.brain.homeManagerModules.default ];

  programs.brain = {
    enable = true; # the CLI and the background watcher
    pollInterval = 30; # seconds; default is 5

    # Optional: use absolute paths for non-default transcript/index locations.
    # environment = {
    #   CODEX_HOME = "/home/alice/custom-codex";
    #   BRAIN_DB = "/home/alice/.local/share/brain/index.db";
    # };
  };
}
```

| Option | Default | Purpose |
|---|---|---|
| `programs.brain.enable` | `false` | Install the CLI and enable the launchd or systemd watcher. |
| `programs.brain.pollInterval` | `5` | Positive integer seconds between scans and incremental index updates. |
| `programs.brain.package` | This flake's package | Override the package installed and run by the service. |
| `programs.brain.environment` | `{}` | Environment variables for custom transcript paths or `BRAIN_DB`. |
| `programs.brain.installHooks` | `false` | Run `brain install` for Claude Code, Codex and Pi at every switch. |

Existing per-agent options keep their selections. An explicit `installHooks = false;`
disables the activation step. Former `services.brain.*` names still work with a warning.
Use literal, absolute paths in `environment` and keep secrets out of the Nix store.

The watcher starts at login, scans immediately and polls without overlapping scans.
It runs at low CPU and I/O priority. Check it with `brain service status`.

| Host | Watcher | Logs |
|---|---|---|
| macOS | launchd agent `local.brain` | `~/Library/Logs/brain.log` |
| Linux or WSL | systemd user service `brain.service` | `journalctl --user -u brain` |

On Linux the module defaults `systemd.user.startServices` to `"sd-switch"` to apply
package and interval changes. Explicit `false` and `"suggest"` settings are respected.
WSL needs a systemd user manager. Configure lingering separately for logged-out use.
Home Manager owns the watcher. Name the harnesses explicitly when running
`brain install` to avoid writing a second service definition.

### Agent hooks with Home Manager

Use the following option to merge hooks into writable harness settings at every switch.

```nix
programs.brain = {
  enable = true;
  installHooks = true;
};
```

Home Manager runs `brain install` after its own mutable settings merges. It targets
configured `programs.claude-code`, `programs.codex` and `programs.pi-coding-agent`
and detected harness directories, using `environment` overrides. A failed write
warns without stopping the switch. Unchanged switches stay quiet. Deleted hooks
return at the next switch. Disabling `installHooks` leaves existing hooks in place.
Use `brain uninstall --claude --codex --pi` to remove them.

Hooks use the executable in `/etc/profiles/per-user/<you>/bin` or `~/.nix-profile/bin`
so the path survives updates. If setting up hooks manually, run
`brain install --claude --codex --pi` after the first switch. Pass `--db` before
`install` for a custom index. Review the Codex commands with `/hooks`.

If Home Manager owns the settings file, declare both events in its configuration.
A declared hooks list may replace the previous list, including on mutable settings.

```nix
{ config, ... }:
let
  brief = {
    hooks = [
      {
        type = "command";
        command = "${config.home.profileDirectory}/bin/brain brief --hook";
        timeout = 5;
      }
    ];
  };
in
{
  programs.claude-code.settings.hooks.SessionStart = [ brief ];
  programs.claude-code.settings.hooks.UserPromptSubmit = [ brief ];
  programs.codex.hooks.SessionStart = [ brief ];
  programs.codex.hooks.UserPromptSubmit = [ brief ];
}
```

Codex records trust under `[hooks.state]` in `config.toml`. Keep it writable by
leaving `programs.codex.settings` empty or setting `programs.codex.mutableSettings = true;`.

Pi can use a declarative extension link. `installHooks` leaves this link alone.

```nix
home.file.".pi/agent/extensions/brain-brief.ts".source =
  "${config.programs.brain.package}/share/brain/pi/brain-brief.ts";
```
