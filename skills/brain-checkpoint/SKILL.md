---
name: brain-checkpoint
description: Leave a verified milestone, blocker or completion for another coding session in this project. Use when handing off unfinished work, preparing to switch agents or explicitly closing a Brain task.
---

Save meaningful changes. Hooks already keep the history of requests and replies. Do not write a transcript or store credentials.

1. Read `brain resume --current --json` for the active turn. Preserve any explicit `--db` from the lookup. For a named task, also read `brain resume TASK --json` and use its actual revision. If the task has more turns than you still have in your context, run its `history` command and the other commands in `pages` first, so that `--progress` covers all of them. If you still have the whole session, do not. If the current turn is missing, never guess a token. A deliberate manual checkpoint remains possible.
2. For a new task or a draft whose ID starts with `@`, choose a short stable ID and set `--goal`. For an update, keep the goal and supply `--expect REVISION`. Pass `--turn TOKEN` when it identifies the work you just verified. Omit unavailable options.
3. Record the outcome, the latest constraint and the first check the recipient can perform. Cite only evidence you observed. Limits in characters: goal 200, progress 400, next 240, evidence 300. Name up to eight relevant checkout files with repeated `--file` flags. Paths cannot be symlinks. Supplying files replaces the previous set. Without `--file`, Brain keeps the set you named before. If no file is named at all, the next session gets your next step for review only. The output then lists the files you edited as `files_from_trail`. Save again and name the ones the next step depends on. Files changed by a shell command or a subagent are not in that list, so remember those yourself.
4. Use `--status blocked` with an unblock condition in `--next`. Only close verified work with `--status done --evidence "…"` and no `--next`. Completion is final. On a conflict, reread and reconcile. Never blindly increment a revision or retry without a failed turn token.

```sh
brain checkpoint retries --goal "Fix timeout retries" \
  --progress "Reproduced the timeout after restart" \
  --next "Check the fallback timer" --file src/retry.py \
  --evidence "Restart test fails" --turn "$turn" --json
```

For a portable handoff, use `brain resume TASK --markdown`. Review it before sharing.
