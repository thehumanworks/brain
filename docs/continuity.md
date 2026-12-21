# Brain as a handoff between agents

**The useful unit is a decision the next agent can check.** A previous answer
may help. A checkpoint also says what remains, who recorded it and which files
to verify. When neither has enough support, the agent should spend zero attention on it.

```mermaid
flowchart LR
    Q[First prompt] --> P{Same project?}
    P -->|No| S[Silence]
    P -->|Yes| T{Task named or matched?}
    T -->|Yes| V{One current, open task without detected drift?}
    T -->|No| D{One supported reply?}
    V -->|Yes| R[One optional reference]
    V -->|No| S
    D -->|Yes| R
    D -->|No| S
    R --> O[Recheck on open]
```

## What I found

I reviewed [the original tree](https://github.com/thehumanworks/brain/tree/ea22a2862465f5453dcbf25aa9a5c5d6bc9598e5).
It was already good at **finding history**. The [indexer](../src/brain/indexer.py)
resumes append-only logs, deduplicates replayed messages and follows compressed
Codex rollouts. [SQLite FTS5](../src/brain/query.py) keeps search local and inspectable.
A typed SDK, an independent watcher and a lazy-loaded browser let agents use
the command line without starting a UI or a model service.

The bottleneck was **deciding what to bring forward**. Startup knew the directory
and recent sessions before it knew the task. The archive could supply plausible
answers from tool output, a neighbouring project or a turn that had already been
superseded. A Markdown note had no revision check. A second writer could act on
the same stale state. A crash could make a partial scan look complete.

| Decision | Concrete change | Cost or boundary |
| --- | --- | --- |
| Keep the archive recoverable | [Resume after a crash](https://github.com/thehumanworks/brain/pull/4) and [isolate damaged records](https://github.com/thehumanworks/brain/pull/10). A forced stop at 2,000 of 5,001 rows recovered all 5,001 on retry. | Historical rewrites can preserve old rows. A known gap disables automatic recall for that session. |
| Decide ownership before ranking | [Verify linked worktrees](https://github.com/thehumanworks/brain/pull/5), [exclude mixed projects](https://github.com/thehumanworks/brain/pull/12) and [check the receiving checkout's HEAD](https://github.com/thehumanworks/brain/pull/24). | Moved checkouts can miss. Reusing the same path for a different repository remains ambiguous. |
| Let two harnesses hand off safely | [Append a revision](https://github.com/thehumanworks/brain/pull/7), [check its state machine](https://github.com/thehumanworks/brain/pull/14) and [route explicit IDs](https://github.com/thehumanworks/brain/pull/20). | One shared local journal. Revision checks protect the record. They grant no lock on code. Evidence is still a writer’s claim. |
| Keep each answer with its own request | [Verify original blocks](https://github.com/thehumanworks/brain/pull/11), [respect turn order](https://github.com/thehumanworks/brain/pull/19) and [detect skipped prompts](https://github.com/thehumanworks/brain/pull/25). | One reread on upgrade. A rewritten session with conflicting order stays in manual history only. |
| Preserve work across versions | [Snapshot both stores](https://github.com/thehumanworks/brain/pull/29), [offer one command](https://github.com/thehumanworks/brain/pull/30), [refresh existing hooks](https://github.com/thehumanworks/brain/pull/31) and [honor old Home Manager choices](https://github.com/thehumanworks/brain/pull/32). Four historical writers retained all 240,003 original messages, including sessions with missing or truncated sources. | Snapshot space, one scan and a pause for an active Brain-managed watcher. Package and database changes commit independently. |
| Withhold contested answers | [Compare terms](https://github.com/thehumanworks/brain/pull/8), [check rival turns](https://github.com/thehumanworks/brain/pull/16) and [check sessions outside the first 64 hits](https://github.com/thehumanworks/brain/pull/26). | More reads on common queries. A 65th session can still be missed. A past reply can be outdated. |
| Make context optional | [Wait for the first prompt](https://github.com/thehumanworks/brain/pull/9), [recheck on open](https://github.com/thehumanworks/brain/pull/13) and [quote the strongest passage](https://github.com/thehumanworks/brain/pull/17). | At most 512 bytes for a hint and 1,024 by default for the lookup. The agent makes a second call. |
| Keep deliberate inspection cheap | [Read a bounded message window](https://github.com/thehumanworks/brain/pull/6), [check reader types](https://github.com/thehumanworks/brain/pull/22) and [read the relevant turns](https://github.com/thehumanworks/brain/pull/27). A single hit in 2,000 rows sent three rows to Python. | SQLite can still scan rows to locate boundaries. Widely spaced hits can span the whole session. |

## Did less context help?

On [31 synthetic requests](../tests/recall_eval.py), success means returning the
expected session **and** evidence phrase. Silence matters on unrelated and ambiguous
requests. This fixture helped develop the rules.

| Policy | Evidence found / 16 | Silent / 15 negatives | Items sent |
| --- | ---: | ---: | ---: |
| Three recent outcomes | 3 | 0 | 93 |
| Top search result with neighbours | 5 | 14 | 6 |
| Task recall | **14** | **15** | **14** |

In a separate synthetic test, one harness repeated a topic 64 to 1,000 times.
Another agreed or contradicted it. Across all six ordered pairs of harnesses,
checking extra sessions caught **42/42** conflicts, up from zero. It kept the
same citation in **42/42** agreements. The extra sessions can only veto a
hint. [Rules and limits](https://github.com/thehumanworks/brain/pull/26)

The [public report experiment](https://github.com/thehumanworks/brain/pull/15)
uses [SWE Context Bench](https://arxiv.org/abs/2602.08316) issue text as synthetic
session notes. The [ranking change](https://github.com/thehumanworks/brain/pull/16)
passed its predeclared comparison on **470 held-out queries**.

| Count | Earlier rule | Revised rule |
| --- | ---: | ---: |
| Expected report | 140 | **158** |
| Different report | 5 | **2** |
| Different report after removing the expected one | 10 | **7** |

Across both splits, Brain found 300 of 794 same-report matches but only **10 of
102** links to a distinct earlier report. A different ID might still help. On the
310 correct selections, the new passage rule exposed 284 of 295 matched identifiers,
up from 225. These are selection and visibility measures. They do not establish
time saved or coding success. The splits share repositories.

The largest open question is transfer to new work. Even `duplicate` and
`deduplicate` can miss in short prompts. Long or vague requests stay quiet.
Use an exact task ID when available. Keep broader search explicit until a fresh,
time-ordered replay with real handoffs shows more verified task completions without
more irrelevant hints. Count incorrect citations, bytes opened, repeated investigations
and time to the first passing check alongside completion.

## What earns its place

- **Focus on Claude Code, Codex and Pi.** [Retiring Copilot](https://github.com/thehumanworks/brain/pull/3)
  removed 374 net production lines, its schema fixture and a prefix replay path.
  Old indexed messages remain available for explicit inspection.
- **Keep chronology and the TUI for investigation.** Neither should run to decide
  a first prompt. A [cross-process test](https://github.com/thehumanworks/brain/pull/21)
  replaces a one-off Pi workflow about uncommitted TUI changes. The
  [scroll tests](https://github.com/thehumanworks/brain/pull/28) wait for a rendered conversation.
- **Keep the task journal separate.** Rebuilding a search index must never erase
  a handoff. [Private creation modes](https://github.com/thehumanworks/brain/pull/18)
  protect new files on POSIX. Existing permissions stay unchanged.
- **Keep Python and SQLite.** The failure cases were about scope, evidence and
  transaction boundaries. The fixes need no new runtime dependency. Most of the
  added complexity sits in [task state](../src/brain/checkpoints.py), [selection](../src/brain/retrieval.py)
  and updates. The [contracts](contracts.md) record the limits of each guarantee.

## What other tools taught me

| Primary source | Takeaway for Brain |
| --- | --- |
| [Beads](https://github.com/gastownhall/beads) exposes ready work and an atomic claim. | A second writer must detect a stale handoff. Brain stops at revision conflicts. |
| [Claude-Mem](https://github.com/thedotmack/claude-mem) separates discovery from fetching full observations. | Offer a pointer first. Fetch and validate one passage only on demand. |
| [Entire](https://docs.entire.com/guides/sessions/overview) links checkpoints to commits. | Compare HEAD and selected uncommitted files in the receiving worktree. |
| [CASS](https://github.com/Dicklesworthstone/coding_agent_session_search) offers multi-provider search and machine-readable output. | Keep exploratory search available separately from automatic context. |
| [Anthropic’s long-running harnesses](https://www.anthropic.com/research/effective-harnesses-for-long-running-agents) use written progress and verification. | Record the next action and require reported evidence on completion. |
| [LongMemEval](https://arxiv.org/abs/2410.10813) tests updates and abstention. [MemDev-Bench](https://arxiv.org/abs/2610.27524) emphasizes historical order. | Test stale revisions, withheld evidence and strictly earlier linked reports. |
