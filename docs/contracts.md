# Continuity contracts

Run `uv run --locked --extra test python -m unittest discover -s tests`.
The arguments below explain the properties being checked. Generated cases exercise the
implementation. They do not constitute a proof over all inputs.

## Self-update

```mermaid
stateDiagram-v2
    [*] --> Inspect
    Inspect --> [*]: check only or decline
    Inspect --> Lock: self-update or accept
    Lock --> Pause: active owned watcher
    Lock --> Apply: no active owned watcher
    Pause --> Apply
    Apply --> Scan: installed revision verified or software unchanged
    Apply --> Release: manager failed
    Scan --> Release: completed or failed
    Release --> [*]: restore prior watcher state
```

The terminal browser can offer an update once per day. The check reads the
revision of the public `main` branch via Git for eligible installations.
`BRAIN_NO_UPDATE_CHECK=1` disables offers. No prompt text, history, local
paths or database contents are sent for the check. Agent hooks never enter
this path. Explicit `brain self-update --check` stops before the lock.

**Guards** • An application change requires explicit consent and an unpinned
Brain source. Use the [uv tool receipt](https://docs.astral.sh/uv/concepts/tools/)
or matching [Nix profile](https://nix.dev/manual/nix/latest/command-ref/new-cli/nix3-profile-upgrade).
Checkouts must be clean and fast-forwardable on the official main branch.
For a copied checkout, compare the installed Python and extension files with
the checkout. A pending marker in the uv environment allows retrying a
failed reinstall after Git advanced, even when the two revisions now match.
Pinned or externally managed packages stay with their owner. Compare commits
even when the Python package version is unchanged.

**Argument** • The update lock excludes a second updater in this user cache.
The only paths to a scan are local execution or successful package replacement
followed by a matching installed revision. After replacement the installed
executable performs the migration. A failed manager call cannot dispatch
this scan. The service cleanup runs on success, exceptions and cancellation.
It reuses the original configuration. A stopped watcher is never started.

The manager and SQLite have separate transactions. A failed scan can leave
new software installed. A hard process kill can interrupt service restoration.
An independent foreground watcher or a declarative service stays under its
owner's control. [Update tests](../tests/test_update.py) verify the boundaries.

### Existing integrations

The preview and the installed program each identify the old templates
independently. A missing file, symlink, disabled integration or different
executable is ineligible. For Claude Code and Codex, require the generated
startup matcher and command, including the configured database. Preserve
that command and append one prompt hook. For Pi, restore the placeholder
and require the digest of the original packaged template. For the retired
adapter remove only the generated entry in its dedicated hook file.

Every successful rewrite removes its own triggering condition. A second
run on unchanged inputs therefore writes nothing. Codex trust stays with
Codex. A final text comparison before replacement catches intervening edits
up to that read. This is not a lock on external settings editors.
[Integration tests](../tests/test_upgrade_hooks.py)

## Automatic format changes

Let M be all original message IDs, keys, timestamps, roles, kinds and text,
J the task revision history and C the disposable transcript offsets. For a
supported old format, a successful schema change keeps M, never writes J and
sets C to empty. Later scans may append messages. Only validated sessions
can supply automatic replies.

```mermaid
stateDiagram-v2
    [*] --> Old
    Old --> Copying: first writer takes SQLite lock
    Copying --> Prepared: both available stores copied and checked
    Prepared --> Published: stage schema edits and publish snapshot
    Copying --> Old: copy failed
    Prepared --> Old: edit or publication failed
    Published --> Old: interrupted before commit
    Published --> Current: commit schema and version together
    Current --> Current: later opens
```

**Argument** • Both creation and migration recheck the version and schema under
`BEGIN IMMEDIATE`. Unknown offset layouts fail before any rows are cleared.
At most one writer can commit the transition. A second writer observes
the committed version or retries from the original. SQLite's
[backup API](https://www.sqlite.org/backup.html) includes committed WAL
pages. Brain checks each copy before publishing a private sibling directory
named `<index>.v<old>-<suffix>`. The journal, when present, is a separate
snapshot and may advance independently. No SQL in the transition updates
message contents or deletes messages. Scan offsets and eligibility change
in the same transaction as the version. After a process exit SQLite can
therefore expose only the old or the committed schema. New writers check
the format again in each batch transaction.

The snapshots use disk space and contain private data. A crash can leave
a `.partial` directory or an extra snapshot. The argument assumes local
SQLite locking and atomic directory rename. It covers process interruption,
not arbitrary filesystem damage or old binaries already running without a
version guard. [Migration tests](../tests/test_migration.py) exercise both
stores, locked and failed writes, six contenders and an abrupt exit.

## Transcript recovery

`p` counts decompressed bytes through the last complete line. `M(p)` is the set of
message keys produced by parsing those lines. A file stamp is its path, size and mtime.

```mermaid
stateDiagram-v2
    [*] --> Reading
    Reading --> Reading: commit batch and p with size = -1
    Reading --> Settled: commit remainder and file stamp at EOF
    Settled --> Settled: same stamp
    Settled --> Reading: file changed
    Reading --> Reading: restart at durable p or zero on mismatch
```

**Invariant** • Every persisted offset ends at a line boundary or zero. Every key in
`M(p)` is stored once for that session. Only a completed scan can skip an unchanged file.

**Argument** • The empty prefix satisfies the invariant. A batch extends it only by
complete lines. SQLite commits the rows, FTS trigger updates, session count and offset
together. Rollback leaves the previous prefix intact. Key uniqueness makes replay
idempotent. No physical size equals −1, so a crash before the last commit always allows a
retry. A final incomplete line contributes no keys or offset until its newline arrives.
A stable, finite append-only transcript therefore converges on retry to the same set of
keys as a single uninterrupted scan.

This assumes atomic SQLite commits and a detectable file change. Rewrites keep historical
messages. A rewrite preserving both the checkpoint line and its offset can escape
detection. In compressed files the offset and on-disk size have different units.

[Recovery tests](../tests/test_recovery.py) stop after a generated commit, reopen the
database, compare rows, counts and search results with an independent prefix model,
then finish a partial line. They also simulate old checkpoints that recorded a full size
too early.

For a detected malformed, newline-terminated record, define its contribution to M as
the empty set. Validate the entire record before appending any messages or metadata
to the batch. This preserves the prefix invariant even when a later block cannot be
encoded in UTF-8. A torn line still waits. A storage fault still aborts the transaction.
[Record tests](../tests/test_records.py) generate nested JSON shapes, exercise compressed
offsets and force a failed SQLite insert.

**Replay order** • Let K be the existing keys in ID order and P the keys of
a full reread, in order of first occurrence. For automatic recall require K
to be a prefix of P. At position i in K, a lower rank is a duplicate, rank i
extends the verified prefix, and a higher or unseen rank proves a mismatch.
EOF before all of K also fails. Until K is verified or a gap committed, a
restart begins at zero. This prevents an interrupted reread from forgetting
the comparison. Once verified, new keys can only append. Generated tests
compare interrupted replays with the prefix relation, including duplicates,
insertions, reorderings and truncations.

Full rereads hold one rank per old key in the current session. Incremental
appends skip this step. Each complete JSON line is decoded before dispatch.
An escaped type is valid. A broken line or unreadable user turn marks a gap.
Recognized empty tool receipts do not start a turn.

## Locality

Let R(p) be the main checkout of the nearest Git boundary of p, or p itself outside Git.
For a project rooted at r, the allowed working directories are existing directories d
with R(d) = r. At home and above, require d = r. Outside Git, require d = r as well.

A path prefix only narrows the candidates. Membership still requires the resolved Git
boundary, including both directions of a linked worktree registration. Applying exact
membership before ranking and limiting prevents a higher-scoring outside session from
taking a slot. An empty allowed set yields zero rows. The index stores paths, so a
different repository later occupying the **same** path remains indistinguishable.

[Project fixtures](../tests/test_project.py) exercise the same membership assertions
for search, list and briefs using an actual linked worktree and a nested repository.

A session may change directories. Fold its reported locations in transcript order.
No location is the identity. A conflict is absorbing, even after a return to the
original checkout. Two identical paths, or two existing paths with the same verified
root, retain the first. Any other pair conflicts. On a stable filesystem this is
associative because agreement on a root is an equivalence relation. Thus batching
cannot affect ownership. The tests check all 216 triples of six representative states.
Local readers exclude conflicts. Explicit, unfiltered history retains their messages.

## Evidence windows

Within a single snapshot, resolve one (agent, session) and require that the anchor
belongs to it. Filter out hidden tools except the anchor. Order by timestamp (nulls
first) and then message ID. For anchor rank i starting at zero and radius c ≥ 0,
the returned slice is [max(0, i − c), min(n, i + c + 1)). Its length is at most 2c + 1.
Missing anchors produce an error before any message text is returned.

[Window tests](../tests/test_replay.py) compare SQLite's output to an independent
in-memory slice and count how many message objects were constructed.

## Task checkpoints

```mermaid
stateDiagram-v2
    [*] --> Active
    [*] --> Blocked
    [*] --> Done: already completed with evidence
    Active --> Active
    Active --> Blocked
    Blocked --> Blocked
    Blocked --> Active
    Active --> Done
    Blocked --> Done
    Done --> [*]
```

For each key k = (canonical project, task), let H(k) be a sequence of immutable records.
Creation uses expected revision 0. Write w is enabled exactly when its fields and paths
are valid and all of the following hold.

1. `w.expect = length(H(k))` and the last record, if any, is not done.
2. A new goal is present on creation. Every subsequent record keeps it.
3. Active and blocked require a next step. Done requires evidence and forbids a next step.

An enabled write appends one snapshot with revision `w.expect + 1`. Every other history
is unchanged. A rejected write leaves all histories unchanged.

**Safety argument** • The empty history satisfies uniqueness and has no completed task.
By induction an append preserves its prefix and assigns exactly the next number. The
done guard makes completion terminal. SQLite serializes `BEGIN IMMEDIATE` transactions
before reading the current revision. Once one writer commits revision r+1, any other
writer expecting r fails the guard. A failure before commit leaves no new revision.
This covers cooperative writers on a local SQLite filesystem. It gives neither an
exclusive lease on the code nor an atomic snapshot of a changing filesystem.

[Tests](../tests/test_checkpoints.py) exercise all 96 combinations of previous state,
requested state, revision match, next step and evidence, plus generated interleavings,
two six-writer races and a handover across real Git worktrees.

## Dialogue eligibility

The raw archive and task recall have different acceptance rules. A text row is eligible
only after an original record with matching identity, timestamp, role, kind and text
confirms it. An absent original cannot confer eligibility. Disqualifying observations
take precedence over duplicates. A mixed Claude record stays whole for search. Codex
commentary and aborted Pi replies also stay searchable.

| Session state | Transition | Automatic eligibility |
| --- | --- | --- |
| Unknown or scanning | Initial migration or intermediate commit | No |
| Complete | End of file without a detected gap | Only checked dialogue |
| Gap | A detected malformed record or an incompatible replay order | Never in this index |

The writer commits classifications, scan state and offsets together. Once a gap is
recorded, later batches preserve it. Only complete sessions enter the candidate set.
Both ends of a selected turn must qualify independently. This prevents pairing a
prompt with a reply across a **detected** missing record. It cannot detect omitted
lines or infer a missing end-of-turn signal from a provider that never wrote one.

Format 4 discards only scan offsets when upgrading from 2 or 3. It replays available
sources into the same unique message keys and updates eligibility separately from
insertion. [Migration tests](../tests/test_dialogue.py) compare every original ID, key
and text, including absent transcripts, and check that replay leaves the journal alone.

A migration never deletes a message. A format 1 Pi reply may combine several
blocks. Preserve the original even when its file still exists. After a crash
or truncation this may be the only complete copy. A replay can append the
separate blocks. If the order of keys conflicts, the session stays in
manual search only.

Format 5 also requires a fresh pass over format 4 sessions. Older scans could
silently skip a turn before decoding its JSON. The upgrade preserves earlier
gaps and resets eligible sessions to unknown. The reader withholds automatic
transcript replies on older formats. Manual history stays available.

## Task recall

```mermaid
flowchart LR
    Q[Task] --> G{Specific?}
    G -->|no| S[Silence]
    G -->|yes| T{Matching task?}
    T -->|yes| C{Unique best / open / no detected drift / other session?}
    C -->|yes| P[One checkpoint]
    C -->|no| S
    T -->|no| R{Matching turn with one winning answer?}
    R -->|yes| A[One reply]
    R -->|no| S
```

Let Q be the distinct case-folded terms remaining after [tokenization and stop
words](../src/brain/retrieval.py). Reject inputs over 4,096 characters or 16 terms.
A candidate has the shape of a match only if its whole-term intersection M with Q
satisfies all three conditions.

1. |M| ≥ 2 or M contains an identifier-shaped term such as a file path or camelCase symbol.
2. Every identifier-shaped term in Q is in M.
3. 4 × |M| ≥ 3 × |Q|.

Rank by |M|. First compare the latest revision of each local task. Any qualifying
task prevents a fallback to transcripts, including when the best one is ambiguous,
closed, excluded or has detected drift. Recheck the winning revision on resume.
Without a task match, consider up to 64 FTS-ranked dialogue hits from eligible
sessions. A turn starts at a user text and ends at the next such boundary or EOF.
Only its prompt and final text reply can score, with no tool activity after that
reply. Exclude recognized synthetic prompts. On equal scores prefer the later turn
within a session. Across sessions tied winners must have the same complete reply.

**Bound** • The branches are disjoint and each returns zero or one result. The CLI
encodes the whole result before choosing between it and the empty response. For
any accepted budget B ≥ 5, UTF-8 bytes including the newline are ≤ B, since even
the JSON empty response is just five bytes. This proves an output bound and eligibility
under the recorded classifications. It cannot prove semantic relevance, completeness
outside the candidate window or that a past claim is true.

### Regression fixture

```sh
uv run --locked --extra test python tests/recall_eval.py
```

[Fourteen synthetic conversations](../tests/recall_eval.py) span the three adapters.
Success requires the expected session **and** evidence phrase. The explicit search
baseline inspects one hit and its adjacent messages. Counts include all 31 requests.

| Strategy | Evidence on 16 answerable requests | Silent on 15 negatives | Items emitted |
| --- | ---: | ---: | ---: |
| Three recent outcomes | 3 | 0 | 93 |
| Search top hit ±1 | 5 | 14 | 6 |
| Task recall | 14 | 15 | 14 |

This is a development fixture, not a field estimate. Two paraphrases with no shared
terms are still misses. [Tests](../tests/test_recall.py) enforce at least 14 hits, no
wrong citations and no irrelevant emissions on this set, plus separate adversarial
and generated byte-budget cases.

## First-prompt hooks

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Armed: startup or clear
    Armed --> Idle: resume / compact / expire
    Armed --> Idle: first submit, then select or abstain
    Idle --> Idle: later submit
```

For one session and index, a start creates an empty mark. A submit must unlink the
mark **before** lookup. With atomic unlink on a local filesystem, at most one submit
can succeed between starts, even if submissions race. A crash after unlink can lose a
hint. It cannot repeat one. In Pi the equivalent is a flag cleared synchronously before
awaiting a subprocess. This relies on ordered harness events and a unique session ID.
A fresh start or clear may arm again.

The hook generates a command from a reference and the configured database path.
It never interpolates a session title or ID, quote, query, goal or next action.
The optional JSON envelope is at most 512 bytes including the newline. Brain offers
the command only if the corresponding lookup would fit the default 1024-byte budget.

[Hook tests](../tests/test_hooks.py) compare generated event sequences to a two-state
model, race six real CLI processes and run the installed Pi extension's callbacks
against the CLI with a conflicting database environment variable.

## Reference validity

`brain recall --open` has just two possible results, the cited excerpt or silence.
There is no fallback search. The reference contains a local equality fingerprint.
It grants no permissions. No query or excerpt is stored to support a lookup.

| Citation | Required at lookup |
| --- | --- |
| Task | Same project and current revision, still open and eligible, drift checks still pass |
| Reply | Same project, harness, session, ID, time, content and excerpt position, still a qualifying turn end |

Assume unchanged serialization and no fingerprint collisions. A successful lookup
must pass the eligibility rules and reproduce the reference. Changing any bound field
therefore invalidates it. A task that advances can never return to an earlier revision.
Explicit `resume --revision` remains a historical read. A reply reference checks the
cited answer, without re-ranking newly written history or confirming that an old
answer still describes the code. [Tests](../tests/test_references.py) reuse an ID
after a rebuild, close a task, change files and append a tool call.
