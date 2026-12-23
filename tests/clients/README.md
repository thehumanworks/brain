# Test the installed clients

From the repository root on Linux, run

```sh
cargo build --locked
scripts/test-clients
```

Use Node.js 22 or newer, Git, `ip` from iproute2, `unshare` and `script` from util-linux, and the three client executables on PATH. Set `BRAIN_BIN` to test a different build or `CLAUDE_BIN` to point at a native Claude Code executable. The test needs user, PID and network namespaces. If your system disables them, run it on a Linux machine that supports them.

The script runs the interactive clients in pseudo-terminals. It creates a disposable home, Git checkout and journal for each pair. Only loopback is available. The client environment contains synthetic credentials and a local provider address. The test accepts the six generated Codex hooks and Claude's single lookup in that disposable home. It never asks for persistent shell permission.

A successful run reports eighteen passes.

- Six directed transfers check the submitted request, pointer without saved prose, actual shell tool result and receiver's saved answer.
- Three trail checks have each client write a file, run a command that works and run one that fails. They compare the timeline with what that client is known to report. Codex applies the patch from a shell command here, because its patch tool needs a model from its own catalog.
- Three batch checks run `claude -p`, `codex exec` and `pi -p` after interactive setup. Each must leave the list of handovers unchanged.
- Three session file checks run in projects that opted in with `--transcripts`. After the source has answered, the file Brain recorded must exist and contain the request.
- One crash check sends a correction to Claude, which starts a command that never ends. After both are recorded, the test kills Claude. Codex must recover the correction as pending review with no old action, and see that command as `started`.
- Two menu checks add a second note through the hook command. The receiver opens a menu, asks, and gets the answer as a real prompt. It then runs the command of the chosen entry. The answer and the reply must be on that task, with no third note.

Codex's own `apply_patch` tool and Claude's `Edit` and `NotebookEdit` do not run here. They were tested only with constructed payloads, in the Rust tests.

The provider scripts the decision to open a handover. This test cannot establish how often a model will follow the instruction. The test journal is in the private temporary directory so the default Codex sandbox can consume the reference. A real journal in a read-only location may need one-time approval to run the lookup.

Tested with Claude Code 2.1.356, Codex 0.179.0 and Pi 1.11.0. If a client changes its prompts, inspect the terminal output before updating the test.
