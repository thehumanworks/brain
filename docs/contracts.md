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

### Local Nix configurations

`self-update --flake DIR` takes a separate path before installation discovery.
Require exactly one direct, unpinned Brain input and a lock consistent with the
configuration. Resolve its name from the root input map, even when the node ID
differs. Pass that name to [Nix](https://nix.dev/manual/nix/latest/command-ref/new-cli/nix3-flake-update.html)
and leave any dependency changes to Nix. Preview directs the result to a temporary
file. Neither path switches generations, touches agent settings or opens the index.
This assumes no concurrent edits to the configuration while Nix runs.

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

### Machine-checked obligations

```sh
uv run --locked --extra test python tests/checkpoint_spec.py
```

The [executable specification](../tests/checkpoint_spec.py) models one task as an
unbounded revision and an array of snapshots. It checks ten claims with Z3. Each
requires satisfiable premises and no satisfying counterexample. An unknown result,
including a timeout, fails the check. The same symbolic write guard supplies expected
answers for all 96 SQLite cases.

| Assumption | Consequence |
| --- | --- |
| Empty journal, then any serialized sequence of writes | Valid current state by induction |
| Accepted write | Exactly one new slot, prior records and goal preserved |
| Rejection or completed task | No change |
| Two enabled writers with the same expectation | Once either commits, the other cannot commit |
| An open revision advances | Its automatic reference becomes stale and stays stale |

This proves properties of the abstract transition system. The implementation link is
tested. The solver does not verify SQLite, serialization, filesystem reads, eligibility
heuristics or the truth of a writer's evidence.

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

**Turn order** • In one append-only session, the writer visits records and blocks
in file order. Inserting each new key assigns it a larger SQLite row ID. Replays
of a key keep its ID. Therefore the first-observed order of distinct records is
independent of provider clocks. Use that order to pair prompts with answers and
to select the last request in a brief. The tests exhaust 256 timestamp assignments
for two turns. Rewrites cannot reconstruct the earlier position of a previously
unseen record. Manual chronological browsing still sorts by timestamp and ID.

**Hit range** • For one session, let a and b be the smallest and largest hit IDs.
Read from the last user text at or before a through the row before the first
user text after b. If either boundary is missing, use a or EOF respectively.
Every turn containing a hit lies inside this range. No answer before the first
request can qualify. An ineligible request also ends a turn. Replacing the next
boundary with EOF therefore yields exactly the same eligible pairs as a full
scan. [Generated tests](../tests/test_dialogue.py) compare both results. SQLite
can still examine every row to locate the boundaries.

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

**Named handoff** • Before topic matching, recognize a whole request of the form
`resume task ID`, `continue task ID` or `brain resume ID`, optionally preceded by
`please`. The ID is one token, optionally in backticks. Match the verb without
regard to case and the ID exactly. Only that project's current record for the ID
can qualify, under the same checks as a topic match. Missing directory, missing task
or failed checks all end the lookup. Uniqueness follows from the journal key.

**Topic lookup**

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
For the whole-term intersection M of a candidate with Q, write m = |M| and n = |Q|.
A query needs at least two terms or a code identifier. A candidate must match
**every** identifier in the query, such as a path or a camelCase symbol. It also
needs either 4m ≥ 3n, or an identifier, m ≥ 3 and 2m ≥ n.

Rank by m. First compare the latest revision of each local task. A candidate task
vetoes transcript fallback, even if it is closed, excluded, ambiguous or has drifted.
A task must also reach 4m ≥ 3n to be shown. Recheck the winning revision on resume.

Without a task candidate, consider up to 64 FTS-ranked dialogue hits from eligible
sessions. A turn starts at a user text and ends at the next such boundary or EOF.
Only its prompt and final text reply can score, with no tool activity after that
reply. Exclude recognized synthetic prompts. On equal scores prefer the later turn
within a session. Across sessions tied winners must have the same complete reply.

**Partial replies** • Let d count the winner's matched terms absent from every
considered turn in **other** sessions. Let r be the highest overlap in those turns,
or zero. Include weak hits when computing both numbers.

| Winner's coverage | Additional requirement |
| --- | --- |
| All terms | None |
| At least three quarters, but incomplete | d ≥ 1 or m ≥ r + 2 |
| Lower, with a named identifier and at least three matches covering at least half | d ≥ 2 |

On rejection, return silence. Never try the runner-up. For a fixed winner and
candidate window, adding rival evidence can only shrink the set of distinguishing
terms and increase or preserve r. A rejected partial match therefore stays rejected.
[Generated cases](../tests/test_recall.py) check this property. Replacing hits at the
64-hit cutoff can change the set of rivals. Distinct here means within the observed
window, and lexical support does not imply the answer is useful.

**Bound** • The branches are disjoint and each returns zero or one result. The CLI
encodes the whole result before choosing between it and the empty response. For
any accepted budget B ≥ 5, UTF-8 bytes including the newline are ≤ B, since even
the JSON empty response is just five bytes. This proves an output bound and eligibility
under the recorded classifications. It cannot prove semantic relevance, completeness
outside the candidate window or that a past claim is true.

### One busy session

Let H be the ranked hits after project, source and session exclusions. Only
the first 64 can supply an answer. Also check the first hit from each of the
first 64 distinct (agent, session) pairs in H. Each additional session
can veto a weaker winner or a tied winner with different text. On equal
coverage prefer the original citation over a matching duplicate.

**Bound** • For a limit L ≥ 1 the two sets overlap on at least the first hit
when H is nonempty. Their union therefore contains at most 2L − 1 hits
(127 here). The original turns and their relative order stay fixed.
An extra session can never win. Every original tie still exists and extra
evidence can only weaken support for a partial match. The result is thus
the original citation or silence. [Generated tests](../tests/test_recall.py)
check both properties. This does not bound the number of rows SQLite reads.
A 65th session or a later hit within a displaced session can still be missed.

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

### Public report test

[Protocol, pinned data and baselines](https://github.com/thehumanworks/brain/pull/15)
use synthetic turns built from [SWE Context Bench](https://arxiv.org/abs/2602.08316).
The promotion rule was fixed before scoring held-out queries. Compared with
`702ee7b`, require more correct choices with no increase in either other column,
summed across the two held-out probes. Candidate `902edc5` passed.

| Split and probe | Correct before → after | Other before → after | Other when withheld |
| --- | ---: | ---: | ---: |
| Development, same report (373) | 132 → 147 | 2 → 1 | 8 → 3 |
| Development, earlier linked report (53) | 4 → 5 | 3 → 2 | 3 → 3 |
| Held-out, same report (421) | 137 → 153 | 4 → 1 | 9 → 6 |
| Held-out, earlier linked report (49) | 3 → 5 | 1 → 1 | 1 → 1 |

Other means a different report ID. A different report can still be useful. Most
linked queries went unanswered. This experiment measures selection, without
assessing excerpt quality or whether an agent solved a task. Both splits share
repositories. Future ranking changes need fresh confirmation queries.

### What fits in a reply

Leave short replies intact. For longer replies choose a 316-character passage in
the whitespace-normalized answer. Reserve four characters for omission markers.
Maximize the number of distinct complete matched identifiers, then the number of
distinct complete matched terms. A term found only in the request earns no credit.

**Argument** • For an occurrence [a,b) and width w, the integer starts that include
it are exactly [b−w,a], intersected with valid passage starts. Union the intervals
for each term so repetitions earn one vote. For k terms, give each identifier
weight k+1 and each other term weight one. A single extra identifier outweighs
all ordinary terms. The total is constant between consecutive interval boundaries.
Sweeping those boundaries therefore visits every possible score. No hit gives
the prefix. A reference saves the chosen position, so looking it up needs no query.

[Generated tests](../tests/test_references.py) compare the result with every
possible slice on short strings, including Unicode case folding and overlapping
terms. For the 310 correct report selections across both splits above, 225 of
295 matched identifiers appeared in the previous excerpts and 284 in the new ones.
This counts visible terms. It cannot measure the truth or clarity of an excerpt.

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

For a checkpoint compare the recorded and receiving checkout's HEAD values.
If both are unavailable, `head_changed` is unknown. Otherwise it is true exactly
when they differ. This includes a first commit, a lost HEAD or newly available Git.
Detected drift blocks automatic recall. Explicit resume still shows the record.
Git reads target the checkout's own `.git` and clear inherited repository paths,
following [Git's guidance on foreign checkouts](https://git-scm.com/docs/githooks).
This does not compare the complete working trees. Only named files are checked.
