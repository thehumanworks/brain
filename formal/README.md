# Checked handovers

Run `scripts/formal` from the repository root. Add `--traces` to print the
counterexamples. This developer check uses Java (tested with OpenJDK 21),
curl and either sha256sum or shasum. It downloads [TLA+ tools 1.8.0](https://github.com/tlaplus/tlaplus/releases/tag/v1.8.0)
once and checks the pinned SHA-256 on every run. To run offline, put
`tla2tools-1.8.0.jar` in `$BRAIN_FORMAL_CACHE` or its default location,
`$XDG_CACHE_HOME/brain/formal` (normally `~/.cache/brain/formal`).
The script runs TLC with one worker and a 512 MiB heap in a temporary
directory under that cache.

## What the checker explores

The [model](Handover.tla) starts with one active task at revision 1.
The [configuration](Handover.cfg) allows two sessions, each preparing
and committing at most one save, and up to two prompts in total. A reply
or interruption can arrive for any previous turn. Two processes in the
same receiving session can race to open one offered reference. The
reference can also be an entry of a menu. Then the user's answer is a
prompt of the receiving session in a note of its own, and `Pick` opens the
task and moves that prompt to it in one transaction. TLC
explores the reachable state graph within these bounds. A failed guard
leaves the state unchanged. The model allows work to stop at any point,
so deadlock checking is off.

Consider a pending request. The recipient reads its reference, the source
finishes the turn, then the recipient tries to consume the reference. Both
the request generation and the task revision are unchanged. The **handoff
version** must still change, or the recipient can open a superseded note.
The checker compares the outcome, generation and revision at consumption
with those at offer time, independently of the version check.

## Connecting the model to Rust

In the [store](../src/store.rs), the current prompt and result belong to
`handoffs`, the pending offer belongs to `session_links`, and each
successful save appends to `revisions`. The model also records the inputs
to each save and the state at each successful open for checking. Use the
following interleavings as regression cases against the real journal and
hook entry points. Comments in the model name the [clauses](../docs/contracts.md)
each invariant covers.

| Invariant | Interleaving and required observation |
| --- | --- |
| `ReplyCurrent` | Submit A, submit B, deliver the old reply or interruption for A. B remains pending. |
| `RevisionCAS` | Two writers prepare the same `--expect`. Only the first can append in [journal::save](../src/journal.rs). |
| `TurnCurrent` | Prepare a save with a turn token, then capture a correction. Reject the stale token even if the revision matches. |
| `DoneWithEvidence` | Reject completion without evidence or with a next step. After a valid completion reject every further save. Only intentional saves can change status. |
| `ClosedCurrent` | A writer prepares a tokenless completion. A user submits a correction at the same revision. Refuse completion until a checkpoint covers that generation or the writer supplies its token. |
| `FreshOpen` | Between the initial read and final transaction, submit, finish or save. Reject the old reference. |
| `SingleUse` | Let two readers verify the same live reference. At most one can consume it. |
| `ActionCovered` | Capture a newer request, then deliver a reply or save with no turn token. Withhold the old step until a checkpoint covers that generation and verification succeeds. |
| `OwnTurns` | Show a menu, submit the answer, and let another session open the note this began. A choice then leaves the note alone. Without the other session, the choice moves the answer. |

The runner first checks the intact model. It then omits one safeguard at
a time in a scratch configuration. Each of ten runs must produce the
specified invariant violation and TLC exit code 12. Two cases target
`FreshOpen` by dropping the final version comparison or skipping the
version increment on a reply.

## Limits

Each write and final consume is one serialized SQLite transaction. The
model assumes a correct project, session binding and unique turn identity.
Generation 0 represents no captured request. An unlinked save covers only
that generation. A Boolean input summarizes observed file checks and other
action eligibility rules. Freshness holds at the consume transaction.
Files and prompts can change immediately afterwards.

This is a bounded safety check of a protocol. It does not verify Rust,
SQLite, Git, evidence truth, missing events, token handling, expiry, task
selection, divergent draft retention or eventual delivery. TLC uses
fingerprints to identify visited states, so a collision could hide a state.
