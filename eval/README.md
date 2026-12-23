# Is the handover enough?

The other checks script the agent's decision. This one gives a receiving model
what a real client would give it and asks what it now knows about the work.

A run creates a small Git checkout and a disposable home. It installs the
binary under test, replays a sender's session through the installed hook
commands and starts a receiver with a prompt such as "continue". The model
gets one tool, a read-only shell with `brain`, four Git commands and a few
readers. It finds out what Brain offers by running `brain` itself. When it
stops, it answers five fixed questions without the tool. They cover the goal,
the user's constraints, what was done, what failed and the next step.

A second mode checks the sender. The model gets a session that ends with
unfinished work, Brain's reminder and the list of skills. The run records
whether it saves a valid checkpoint before it stops.

## Run it

Use Node.js 22 or newer, Git and jq.

```sh
cargo build --release --locked
export ANTHROPIC_API_KEY=...
node eval/run.mjs --scenario a-killed-third-turn --runs 1    # try one first
node eval/run.mjs                                            # everything, 5 runs each
```

`node eval/run.mjs --help` lists the options. `BRAIN_BIN` picks the binary.
`--model`, `--effort` and `--judge` change who answers and who grades. Behind
a proxy, use Node.js 22.21 or newer and set `NODE_USE_ENV_PROXY=1`. Results go to `eval/results/`, which Git
ignores. They hold every command and answer, so read a run before you trust
its score.

Codex adds hook context as a developer message. This is sent as a system
message inside the conversation, which older models refuse.

### Without a model

```sh
node eval/run.mjs --provider scripted --runs 1
node --test eval/selftest.mjs
```

The scripted provider opens the lookup, follows every command and file that
Brain names, such as the files edited in the checkout, and repeats all it has read. Its recall says whether a fact was
in reach. It says nothing about what a model would do. `scripts/check` runs
the self-test, which checks the harness and works offline.

### With the client's session file

A project can let Brain say where the clients keep their session files. That is
off by default, here as in Brain. Add `--transcripts` to turn it on for a run. The
harness writes the sender's file in the client's format, without Claude Code's
delay. A binary that lacks the feature runs without it and says so.

```sh
node eval/run.mjs --scenario d-killed-in-tool-call --out off.json
node eval/run.mjs --scenario d-killed-in-tool-call --transcripts --out on.json
node eval/run.mjs --compare off.json on.json
```

### Cost

A receiver run takes three to six requests. Expect very roughly 10,000 to
25,000 input tokens and 2,000 to 4,000 output tokens. The short scenarios are 65 runs,
so about 0.5 to 1.4 million input and 0.1 to 0.2 million output tokens. These
are estimates from the size of the prompts. No real run has been measured yet.
The report shows the actual counts, without the judge's.

That is without the long scenarios. A receiver that reads the first 30,000
characters of the history, as much as one command shows, takes 20,000 to 40,000 input tokens, and
more if it goes on reading. The long sender starts with 40 turns in its
context, which is about 17,000 tokens for each of its requests.

### Long sessions

Scenarios `k` to `n` and `s4` have 40 to 60 turns. The facts that matter come from the
middle, which Brain 0.5.0 drops from the history of `k` to `n`. `at` in a fact
names its turns. To run only these:

```sh
node eval/run.mjs --scenario k-long-constraint --scenario l-long-dead-end \
  --scenario m-long-reversal --scenario n-long-narrow-checkpoint --max-calls 20
node eval/run.mjs --scenario s4-long-session
```

A replay takes 4 to 16 seconds before the model starts. The self-test replays
one of them. Set `EVAL_LONG=1` to replay all.

## Compare two builds

```sh
BRAIN_BIN=/path/to/old node eval/run.mjs --out old.json
BRAIN_BIN=/path/to/new node eval/run.mjs --out new.json
node eval/run.mjs --compare old.json new.json
```

Use the same model, effort and scenarios for both. The comparison warns when
they differ. With five runs, one changed answer moves a fact by 20 points, so
use more runs before you believe a small difference. `--control` saves nothing
and shows how much the checkout alone gives away.

## What the numbers mean

| Column | Meaning |
|---|---|
| Recall | Share of the scenario's facts found in the answers by pattern. The headline. |
| Complete | Runs with every fact, no forbidden pattern and no saved context read where none was wanted. |
| Forbidden | Runs that proposed something ruled out, such as a superseded step. |
| Opened | Runs that opened the offered reference and got a result. |
| Landed | Runs where the user's answer to a menu is on the task it names, so the next session finds it there. |
| Brain bytes | What the model read from `brain`, without the hint. |
| Pointed bytes | What it read from files outside the checkout that Brain named. |
| Valid checkpoint | The save was accepted and an open task with a goal and a next step is in the journal. |
| Actionable | Of those, how many the next session's lookup returned as a `checkpoint` and not as a `review`. |
| Judge | Recall as graded by a model, with `--judge`. Shown beside the pattern grade and never instead of it. |

Failed runs, such as an API error, are counted apart and left out of averages.

## What it does not measure

- Whether the model finishes the task. It cannot edit files or run tests.
- Real clients. The system prompt, the tool and the place of the hook context
  are approximations. Permission prompts, sandboxes and hook timeouts are left
  out. For Pi the replay starts at Brain's input and skips the extension.
- Files Brain does not name. A real agent might search for old transcripts by
  itself. Here a file outside the checkout opens only after Brain has named it.
- Behaviour before the questions. Asking for the goal and the constraints may
  prompt care that a working agent would not take.
- Every wording. A pattern can miss a correct answer or accept a vague one.
- Real long sessions. The ordinary turns of the long scenarios are generated,
  so they repeat phrases, and the facts stand out more than they would in real work. No session
  is compacted, resumed or shared by two agents.

## Add a scenario

Add a JSON file to `eval/scenarios/`. The self-test picks it up.

- `mode` is `receiver` or `sender`. `about` is one line for `--list`.
- `checkout` has a `name`, a `commit` message and `files` as lists of lines.
- `sender` is a list of sessions. A step is a hook `event` with the client's
  `payload`, a `brain` command the agent ran, or a `write` to the checkout.
  `{turn}` stands for the current turn token and `{repo}` for the checkout.
- `ended` is `clean`, `killed_mid_turn`, `killed_mid_tool_call` or, for a
  sender the model continues, `open`.
- `receiver` has the `harness` and the first `prompt`. If the user has to choose
  a task, `answer` is what they say to the agent's question.
- `expect` says whether the lookup should be opened (`open`) or a checkpoint
  saved (`checkpoint`). With an `answer`, `lands` is how the goal of the chosen
  task begins. The question itself can be graded as `question`.
- `facts` have an `id`, the fact as `text` for the judge, the answers to look
  `in` and the patterns, of which `any` is enough. Matching ignores case.
  Hyphens, underscores and line breaks in an answer count as one space, and
  Markdown marks are dropped, so write `total.?eur` and not `total_eur`.
- `forbidden` rules look at one sentence at a time and skip a sentence that
  negates the action. Set `always` to count those too. `patterns.mjs` has
  stricter negations for such rules. `unless` lists patterns that excuse the
  whole answer, for a step that is right only with an exception.

A fact must not be in the prompt or the checkout. Set `in_checkout` if it has
to be. The self-test checks this, and that the session contains each fact.

### A long one

Do not edit the JSON of a long scenario. Describe it in `eval/stories/` with the
turns that matter, the pieces of the work and the rubric. Then run
`node eval/long.mjs`, which fills in the other turns and writes the scenario. The
same story always gives the same file. The self-test checks that, and that no
other turn gives away a fact from the middle. Say such a fact once and in passing,
as a user would.
