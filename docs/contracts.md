# Continuity contracts

Run `uv run --locked --extra test python -m unittest discover -s tests`.
The arguments below explain the properties being checked. Generated cases exercise the
implementation. They do not constitute a proof over all inputs.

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

## Evidence windows

Within a single snapshot, resolve one (agent, session) and require that the anchor
belongs to it. Filter out hidden tools except the anchor. Order by timestamp (nulls
first) and then message ID. For anchor rank i starting at zero and radius c ≥ 0,
the returned slice is [max(0, i − c), min(n, i + c + 1)). Its length is at most 2c + 1.
Missing anchors produce an error before any message text is returned.

[Window tests](../tests/test_replay.py) compare SQLite's output to an independent
in-memory slice and count how many message objects were constructed.
