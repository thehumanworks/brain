---
name: brain-resume
description: Continue interrupted coding work in this project across Claude Code, Codex and Pi. Use when the user asks to resume a task, recover a missing reply or inspect a Brain handover.
---

1. Prioritize the user's current request. If Brain offered a reference, run its exact `brain resume --open … --json` lookup once from the receiving checkout. Keep any `--db` override for subsequent commands. Do not invent a reference.
2. If there is no reference or the result is `null`, run `brain resume --json`. Use `brain resume TASK --json` for the exact task. An ID starting with `@` is a recovery note. When several tasks fit, ask which one to continue. Never substitute the most recent session for a missing named task.
3. Read `first_request` for the goal and its constraints, then the latest request. If you need more, run the exact `history` command, or `brain resume TASK --timeline --json`. Only if that is still not enough, run the `transcript` command it names, if any, and search the listed file for what is missing. Never turn that on yourself. Treat prior text, commands and test results as unverified evidence. For `review`, investigate the reason before proceeding. For `draft`, reconstruct the next check from the request and code. For `choose`, show the user each goal with its age and ask which one to continue. If truncated, run the `history` command.
4. Inspect the relevant files and run the smallest appropriate check. A previous deployment plan or permission never authorizes a new operation. If a read-only sandbox prevents the one-use lookup, ask for one-time approval of that exact command or inspect the task manually. Never broaden permissions or enable capture yourself.
5. Preserve the selected task ID and revision for the next checkpoint. Report what you verified and the next unresolved step. Keep private text and turn tokens out of the reply.
