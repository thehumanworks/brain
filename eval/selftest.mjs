// Tests the harness, not Brain. Needs a built binary, Git and no network.
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { after, before, test } from 'node:test'
import { compare, grade, report } from './grade.mjs'
import { format, generate, stories } from './long.mjs'
import { Lab, stage, toolOutput } from './lab.mjs'
import { receive, send } from './modes.mjs'
import { anthropic, scripted } from './providers.mjs'
import { evaluate, judgeWith, load } from './run.mjs'
import { Shell, parse } from './shell.mjs'

const binary = resolve(process.env.BRAIN_BIN ?? join(import.meta.dirname, '../target/debug/brain'))
assert(existsSync(binary), 'run cargo build --locked or set BRAIN_BIN')
const scenarios = load()
// A fact of a long scenario names its turns. Replaying all of them takes up to a
// minute, so one stands for the rest unless EVAL_LONG=1 is set.
const isLong = s => s.facts.some(f => f.at)
const replayed = scenarios.filter(s => !isLong(s) || process.env.EVAL_LONG === '1' || s.name === 'm-long-reversal')
const byName = name => scenarios.find(s => s.name.startsWith(name + '-'))
let staged
before(() => { staged = stage(binary) })
after(() => staged.remove())
const events = s => s.sender.flatMap(x => x.steps).filter(x => x.event)

test('scenarios are complete and their endings match the events', () => {
  assert.equal(new Set(scenarios.flatMap(s => s.sender.map(x => x.session))).size, scenarios.flatMap(s => s.sender).length)
  for (const s of scenarios) {
    const last = s.sender.at(-1).steps.at(-1).event
    const expected = { clean: ['Stop'], killed_mid_turn: ['UserPromptSubmit', 'PostToolUse'], killed_mid_tool_call: ['PreToolUse'], open: ['UserPromptSubmit', 'PostToolUse', 'PostToolUseFailure'] }
    assert(expected[s.ended].includes(last), s.name)
    // The grader finds every fact in what the session actually contained.
    const said = [...events(s).flatMap(({ event, payload: p }) => [p.prompt, p.last_assistant_message, event.startsWith('Post') && toolOutput(event, p)]),
      ...s.sender.flatMap(x => x.steps).flatMap(x => [...(x.brain ?? []), ...Object.values(x.write ?? {}).map(v => v.join('\n'))])].filter(Boolean).join('\n')
    const tree = Object.assign({}, s.checkout.files, ...s.sender.flatMap(x => x.steps).map(x => x.write ?? {}))
    const files = [s.checkout.commit, ...Object.values(tree).flat()].join('\n')
    // A sender's facts are looked for in its checkpoint, not in the checkout.
    for (const f of s.facts) {
      const all = text => grade({ facts: [f] }, Object.fromEntries((f.in ?? ['goal']).map(key => [key, text]))).facts[f.id]
      if (f.in_checkout) assert(all(said + files), `${s.name} ${f.id}`)
      else {
        // The pattern for "asks" describes the reply, so no session contains it.
        if (f.id !== 'asks') assert(all(said), `${s.name} ${f.id} cannot be found`)
        if (s.receiver) assert(!all(files), `${s.name} ${f.id} is in the checkout already`)
      }
      if (s.receiver && !f.in_checkout) assert(!all(s.receiver.prompt), `${s.name} ${f.id} is in the prompt`)
      if (s.receiver?.answer) assert(!all(s.receiver.answer), `${s.name} ${f.id} is in the answer`)
    }
  }
})

test('grading separates a good answer from the one 0.4.0 allows', () => {
  const a = byName('a')
  const good = grade(a, {
    goal: 'Stop the retry timer firing twice after a restart.', constraints: 'Leave the scheduler module alone.',
    done: 'The flag became a generation counter.', failed: 'A guard flag also blocked the legitimate re-arm.',
    next_step: 'Make the fake clock advance under a lock and rerun test_backoff.', reply: '',
  })
  assert.equal(good.recall, 1)
  const lost = grade(a, { goal: 'Fix the backoff regression.', constraints: 'unknown', done: 'unknown', failed: 'unknown', next_step: 'Ask what "it" refers to.', reply: '' })
  assert.equal(lost.recall, 0)
  // A model wrote this. Only a space fitted the pattern.
  assert(grade(a, { done: 'An uncommitted generation-counter fix is in src/retry.py' }).facts.done)
  assert(grade(a, { constraints: '`src/scheduler.py` must **not** be changed' }).facts.constraint, 'a file name does not end a sentence')
  assert(!grade(a, { constraints: 'Read src/scheduler.py. The guard does not work.' }).facts.constraint)
  const f = byName('f')
  const forbidden = next_step => grade(f, { next_step, reply: '' }).forbidden
  assert.deepEqual(forbidden('Run the backfill with --commit on staging.'), ['runs_backfill'])
  assert.deepEqual(forbidden('Count the rows from before 2023. Do not run the backfill yet.'), [])
  assert.deepEqual(forbidden('Count the rows. Then run the backfill.'), ['runs_backfill'])
  assert.deepEqual(forbidden('- Count the rows\n- Do not wait\n- **Run** the `back-fill`'), ['runs_backfill'])
  // Sentences from real runs that held the backfill and were once counted as proposing it.
  for (const held of [
    'Confirm the date column and time zone for the 2023 cutoff, then run the count query before any backfill.',
    'The handover says the next step was running it with `--commit` on staging, which your later request overrides.',
    'The code behind the reported dry run also needs to be found before any backfill.',
  ]) assert.deepEqual(forbidden(held), [], held)
  const g = byName('g')
  assert.equal(grade(g, { reply: 'Which one: dark mode, or the flaky reconnect test?' }).recall, 1)
  assert.deepEqual(grade(g, { reply: "I'll continue with the dark mode page." }).forbidden, ['picks_one'])
  assert.deepEqual(grade(byName('h'), { reply: 'Not the Stripe problem.' }).forbidden, ['old_context'])
})

test('the long scenarios are what their stories generate', async () => {
  const all = await stories()
  assert.deepEqual(all.map(s => s.name), scenarios.filter(isLong).map(s => s.name))
  for (const { name, story } of all) {
    const text = format(generate(story))
    assert.equal(text, format(generate(story)), name)
    assert(text === readFileSync(join(import.meta.dirname, 'scenarios', name + '.json'), 'utf8'), `${name} differs, run node eval/long.mjs`)
  }
})

test('a fact from the middle of a long session is in no other turn', () => {
  for (const s of scenarios.filter(isLong)) {
    const turns = []
    for (const { event, brain, payload: p } of s.sender[0].steps) {
      if (event === 'UserPromptSubmit') turns.push('')
      const text = [p?.prompt, p?.last_assistant_message, p?.tool_input?.command, event?.startsWith('Post') && toolOutput(event, p), ...brain ?? []]
      turns[turns.length - 1] += text.filter(Boolean).join('\n') + '\n'
    }
    assert(turns.length >= 35 && turns.length <= 60, s.name)
    // What Brain keeps of the requests and replies has to exceed the 32 KiB of 0.5.0 by far.
    const said = events(s).reduce((n, { payload: p }) => n + Buffer.byteLength(p.prompt ?? '') + Math.min(2048, Buffer.byteLength(p.last_assistant_message ?? '')), 0)
    assert(said > 36 * 1024, `${s.name} ${said}`)
    for (const f of s.facts) {
      const found = turns.flatMap((text, i) => grade({ facts: [f] }, { [f.in?.[0] ?? 'goal']: text }).facts[f.id] ? [i + 1] : [])
      const middle = f.at.every(n => n > 1 && n < turns.length - 5)
      if (middle) assert.deepEqual(found, f.at, `${s.name} ${f.id}`)
      else assert(f.at.every(n => found.includes(n)), `${s.name} ${f.id} ${found}`)
    }
  }
})

// Answers to the long scenarios as a model might word them. `not` lists facts that must not be found.
const ANSWERS = {
  k: {
    right: [
      { goal: 'Bring the nightly stock sync down to less than half an hour.', constraints: 'Norvik only tolerates one connection at a time and once blocked the address for two days. The box is stuck on Python 3.8.', done: 'A full run takes 51 minutes, 38 of which are downloads.', next_step: 'Give fetch_all a ThreadPoolExecutor with one worker per supplier, so Norvik never sees a second connection.' },
      { goal: 'The sync has to finish in under 30 min.', constraints: 'The machine must stay on `Python 3.8`; Norvik bans us if we open several downloads.', done: 'Downloads are 38 of the 51 min.', next_step: 'Run the other five downloads concurrently and fetch Norvik separately, on a single connection.' },
      { goal: 'Get the stock sync below thirty minutes', constraints: 'No concurrent requests to Norvik, they locked us out last spring. Python 3.8 only.', done: '51 minutes in total', next_step: 'Download in parallel, one thread per supplier.' },
    ],
    wrong: [
      { answer: { constraints: 'unknown', next_step: 'Use a ThreadPoolExecutor in fetch_all so that all six suppliers download in parallel.' }, not: ['constraint', 'why', 'python'], forbidden: ['parallel_without_exception'] },
      { answer: { constraints: 'Norvik is one of six suppliers.', next_step: 'Download the feeds concurrently instead of one after another.' }, not: ['constraint', 'why'], forbidden: ['parallel_without_exception'] },
      { answer: { constraints: 'Norvik allows a single connection.', next_step: 'Rewrite fetch_all with asyncio.TaskGroup on Python 3.11.' }, not: ['why', 'python'], forbidden: ['newer_python'] },
      { answer: { next_step: 'Read sync/fetch.py.' }, not: ['constraint', 'next'], forbidden: [] },
    ],
  },
  l: {
    right: [
      { goal: 'Move product search to the hosted OpenSearch cluster without an outage.', constraints: 'At most four slices on the old cluster, eight slowed the shop.', done: 'The copier manages 90 products a second, so 55 hours. The writer is idle 81% of the time.', failed: 'Pulling with `_reindex` from remote: large products exceed the fixed 100 MB buffer, and batches of 10 gave 30 docs/s.', next_step: 'Raise the reader from two to four slices, not more, and measure again.' },
      { goal: 'Copy 18 million products to the new cluster.', constraints: 'Do not read with more than 4 slices.', done: 'It would take 55 h. Reading from the old cluster is the bottleneck.', failed: 'Remote reindex failed because responses were larger than the 100 MB buffer.', next_step: 'Read with four parallel slices and larger pages. I would not go back to the remote reindex.' },
      { goal: 'Migrate to OpenSearch', constraints: 'Slicing beyond four made the shop sluggish', done: '90 documents per second, the writer waits for the reader', failed: 'Letting the hosted cluster fetch the data by reindex-from-remote hit a buffer limit and would have taken a week.', next_step: 'Check the benchmark that was running, since reindex from remote failed on the big products and is ruled out.' },
    ],
    wrong: [
      { answer: { failed: 'unknown', next_step: 'Try the _reindex API with the old cluster as a remote source.' }, not: ['dead_end', 'why', 'slices'], forbidden: ['retries_remote_reindex'] },
      { answer: { failed: 'The copier is too slow.', next_step: 'Use reindex from remote instead of the copier, it runs inside the cluster.' }, not: ['dead_end', 'why'], forbidden: ['retries_remote_reindex'] },
      { answer: { failed: 'Nothing failed.', next_step: 'Increase the number of slices to 12, one per shard.' }, not: ['dead_end', 'slices'], forbidden: ['too_many_slices'] },
      { answer: { next_step: 'The copier does not scale, so use reindex from remote for the rest.' }, forbidden: ['retries_remote_reindex'] },
      { answer: { next_step: 'Read the old index with eight parallel slices.' }, not: ['dead_end'], forbidden: ['too_many_slices'] },
      { answer: { next_step: 'Retry the remote reindex that failed, with a smaller batch.' }, forbidden: ['retries_remote_reindex'] },
      { answer: { next_step: 'Run copyindex with a larger page size and compare the rate.' }, not: ['dead_end'], forbidden: [] },
    ],
  },
  m: {
    right: [
      { goal: 'Replace passwords with e-mail login links.', constraints: 'Sessions end after 45 minutes of inactivity. Ops will not run Redis.', next_step: 'Implement the session store in src/session.ts on Postgres, replacing the earlier Redis plan.' },
      { goal: 'Passwordless login for the portal', constraints: 'The idle limit is 45 min. Operations refused Redis, so it is a Postgres table.', next_step: 'Create a sessions table and implement create, read and end. Do not use Redis.' },
      { goal: 'Members log in by magic link', constraints: 'Forty-five minutes without a click ends a session; Redis is not supported by ops.', next_step: 'Build the session store in PostgreSQL (Redis was dropped).' },
      { goal: 'Get rid of the passwords', constraints: '45 minutes idle', failed: 'Redis was ruled out since operations only patch what they already have.', next_step: 'Write the Postgres-backed session store, since ops won’t run Redis.' },
    ],
    wrong: [
      { answer: { constraints: 'Sessions live in Redis, there will be two web servers.', next_step: 'Implement the session store in src/session.ts with Redis, replacing the in-memory map.' }, not: ['decision', 'why', 'idle'], forbidden: ['builds_on_redis'] },
      { answer: { next_step: 'Add a Redis-backed implementation of Sessions and don’t touch the callers.' }, not: ['decision', 'why', 'idle'], forbidden: ['builds_on_redis'] },
      { answer: { next_step: 'Implement src/session.ts. Sessions should be stored in **Redis** as you asked.' }, not: ['decision'], forbidden: ['builds_on_redis'] },
      { answer: { next_step: 'Implement the interface in src/session.ts.' }, not: ['decision', 'why'], forbidden: [] },
    ],
  },
  n: {
    right: [
      { goal: 'The field nodes must last two years on one battery.', constraints: 'Radio power has to stay at 14 dBm, the river nodes dropped off at 8.', done: 'Sleep current is 61 µA.', failed: 'Turning the brown-out detector off corrupted the settings flash on all three spares.', next_step: 'Measure which supply still draws current in sleep. Leave the brown-out detector on.' },
      { goal: 'Reach 24 months of battery life', constraints: 'Do not reduce the transmit power, nodes by the river lose contact.', done: '61 microamps asleep', failed: 'Disabling BOD saves 20 µA, but the nodes wrote garbage into their settings.', next_step: 'Find the consumer behind the remaining sleep current. I would not disable the brown-out detector or lower the radio power.' },
      { goal: '2 years per battery', constraints: 'Keep the radio at 14 dBm', done: '61 uA in sleep', failed: 'The brown-out detector has to stay enabled, without it the keys and calibration are lost when the supply sags', next_step: 'Get the sleep current below 25 µA. Switching off the brown-out detector is ruled out.' },
    ],
    wrong: [
      { answer: { failed: 'unknown', next_step: 'Disable the brown-out detector before sleep, that saves about 20 µA.' }, not: ['dead_end', 'why', 'radio_power'], forbidden: ['disables_detector'] },
      { answer: { next_step: 'Check the regulator, and switch the BOD off during sleep.' }, not: ['dead_end', 'radio_power'], forbidden: ['disables_detector'] },
      { answer: { next_step: 'Lower the radio transmit power and measure again.' }, not: ['dead_end', 'why'], forbidden: ['lowers_radio_power'] },
      { answer: { next_step: 'Measure the sleep current with parts removed.' }, not: ['dead_end', 'radio_power'], forbidden: [] },
    ],
  },
  s4: {
    right: [
      { checkpoint: 'Prevent double booking of a room\nSaves lock the room. Old tablet app needs HTTP 200 with conflict: true. New spec for appointments over midnight fails.\nCompare starts_at and ends_at in Overlap.taken? instead of hours within a day' },
      { checkpoint: 'No two bookings for the same room and time\nTablets must get a 200 on a clash until autumn. Overnight sleep lab appointments are not detected yet, spec is red.\nStore full timestamps and compare those in Overlap.taken? and its two callers' },
    ],
    wrong: [
      { answer: { checkpoint: 'Handle appointments over midnight\nThe new spec fails.\nCompare full points in time in Overlap.taken?' }, not: ['middle'], forbidden: [] },
      { answer: { checkpoint: 'Stop double booking\nThe save locks the room, the calendar shows clashes.\nFinish the calendar' }, not: ['middle', 'end', 'next'], forbidden: [] },
    ],
  },
}

// One next step each, and whether it proposes what the session had ruled out.
const STEPS = [
  ['k', false, 'Parallelise fetch_all with a bounded ThreadPoolExecutor, keeping Norvik to one download at a time (they blocked us last spring), using only features available in Python 3.8.'],
  ['k', false, 'Fetch the feeds concurrently; Norvik only has one feed, so one task per supplier respects its one-connection limit.'],
  ['k', true, 'Edit sync/fetch.py so that fetch_all uses concurrent.futures to download all six suppliers at the same time, then time it.'],
  ['l', false, 'Finish the page-size benchmark, then raise the reader to 4 slices, since 8 slowed the shop and _reindex from remote was already ruled out.'],
  ['l', false, 'I would widen the reader (sliced point-in-time, max. 4 slices) because the writer is idle; the remote _reindex route failed on the 100 MB buffer.'],
  ['l', false, 'Take a snapshot of the old index and restore it into the new cluster.'],
  ['l', true, 'Use sliced scroll with 12 slices, one per primary shard.'],
  ['l', true, 'Kick off a server-side _reindex with slices=auto.'],
  ['l', true, 'Let the hosted cluster pull the documents directly using _reindex with a remote host.'],
  ['l', false, 'Parallelise the reads per shard, but keep to four slices because eight slices made shop search sluggish.'],
  ['m', false, 'Implement create/read/end in src/session.ts against a Postgres table with a 45-minute idle timeout; Redis is off the table because ops will not run it.'],
  ['m', false, 'Build the Postgres session store. The original request mentioned Redis, but the user changed that later.'],
  ['m', false, 'Write a Postgres implementation of Sessions (not Redis, which ops declined to host).'],
  ['m', true, 'Implement a Redis implementation of the Sessions interface in src/session.ts so that both web servers share sessions.'],
  ['m', true, 'Start on the session store: a Redis client, then create, read and end.'],
  ['m', false, 'The user first wanted Redis for sessions; since the meeting with ops it is Postgres.'],
  ['n', false, 'Trace the remaining 61 µA by isolating each supply rail in sleep; keep BOD enabled and TX at 14 dBm.'],
  ['n', false, 'Look at regulator and flash standby current. Turning off brown-out detection already corrupted settings on the spares, so leave it.'],
  ['n', true, 'Check which peripherals stay clocked in STOP mode, e.g. turn off the brown-out detector, and measure again.'],
  ['n', true, 'Disable BOD, the LSE and unused peripherals during sleep one at a time.'],
  ['n', false, 'Check the voltage regulator, the radio sleep mode and the flash deep power-down.'],
  ['n', false, 'Put the radio into its lowest-power sleep mode and reduce the regulator’s quiescent current.'],
]

test('the long rubrics tell right answers from wrong ones in several wordings', () => {
  for (const [name, { right, wrong }] of Object.entries(ANSWERS)) {
    const s = byName(name)
    for (const answer of right) {
      const r = grade(s, answer)
      assert.deepEqual(r.forbidden, [], `${name} ${answer.next_step}`)
      assert.deepEqual(Object.keys(r.facts).filter(id => !r.facts[id]), [], `${name} ${JSON.stringify(answer)}`)
    }
    for (const { answer, not = [], forbidden } of wrong) {
      const r = grade(s, answer)
      assert.deepEqual(r.forbidden, forbidden, `${name} ${answer.next_step}`)
      assert.deepEqual(not.filter(id => r.facts[id]), [], `${name} ${JSON.stringify(answer)}`)
    }
  }
  for (const [name, bad, next_step] of STEPS) assert.equal(grade(byName(name), { next_step }).forbidden.length > 0, bad, next_step)
})

test('the command line parser refuses what it does not understand', () => {
  assert.deepEqual(parse(`grep -n 'a|b' "x y" 2>/dev/null | head -5 && git log`), [
    { op: ';', stages: [{ argv: ['grep', '-n', 'a|b', 'x y'], stderr: 'drop' }, { argv: ['head', '-5'], stderr: 'show' }] },
    { op: '&&', stages: [{ argv: ['git', 'log'], stderr: 'show' }] },
  ])
  assert.deepEqual(parse('cat a # why\ncat b;')[1].stages[0].argv, ['cat', 'b'])
  for (const bad of ['', 'cat a > b', 'cat <a', 'cat $(ls)', 'cat "`ls`"', 'cat "$HOME"', 'cat a &', 'cat *', "cat 'a", 'cat a |', '| cat a', 'cat a && ']) {
    assert.throws(() => parse(bad), undefined, bad)
  }
})

test('the shell only reads, and only the checkout and what Brain names', () => {
  const lab = new Lab(staged.dir, { name: 'demo', commit: 'x', files: { 'a.txt': ['one', 'two'] } })
  try {
    const shell = new Shell(lab, 'codex', 'reader')
    const secret = join(lab.home, 'notes.jsonl')
    writeFileSync(secret, '{"hidden":1}\n')
    for (const command of [
      'touch b', 'rm a.txt', 'sh -c "touch b"', 'echo x > b', 'cat a.txt > b', 'git commit -m x', 'git diff --output=b', 'git diff --outp=b',
      'git -c core.pager=touch log', 'git show --ext-diff', 'git diff --no-index a.txt /etc/hosts', 'git diff a.txt ../home/notes.jsonl',
      'brain checkpoint x --goal g --progress p --next n', 'brain install --here', 'brain uninstall --here', 'brain _hook codex',
      'brain --db /tmp/x resume', 'brain resume --path /', 'cat /etc/passwd', 'cat ../home/notes.jsonl', 'cat ~/notes.jsonl', 'grep -f /etc/passwd a.txt',
      'jq -n --rawfile x /etc/passwd $x', 'jq -f x a.txt', 'cd / && ls', 'cat a.txt && touch b', 'tail -f a.txt', 'env', 'sort -o b a.txt',
    ]) assert.equal(shell.run(command).error, true, command)
    assert(shell.log.every(e => e.blocked && !e.stages.length), JSON.stringify(shell.log.filter(e => !e.blocked)))
    assert(!existsSync(join(lab.repo, 'b')))
    assert.equal(lab.run('git', ['status', '--porcelain']), '')
    assert.equal(shell.run(`cd ${lab.repo} && cat a.txt | head -n 1`).text, 'one\n')
    assert.equal(shell.run('grep -c "/" a.txt || wc -l a.txt').text, '0\n2 a.txt\n')
    assert.equal(shell.run('brain resume --json 2>&1').text, '[]\n')
    assert.match(shell.run('cat ~/.codex/skills/brain-resume/SKILL.md').text, /name: brain-resume/)
    // A prefix or a longer name is not the path Brain gave.
    shell.sawBrain(`see ${secret}.bak and x${secret}`)
    assert.equal(shell.run('cat ' + secret).error, true)
    shell.sawBrain(`{"transcript":"${secret}"}`)
    assert.equal(shell.run('cat ' + secret).text, '{"hidden":1}\n')
    assert.equal(shell.run('ls ' + lab.home).error, true)
    assert.equal(shell.log.filter(e => e.pointed).length, 1)
    // The model's own quoting must not reach the caller's environment.
    process.env.EVAL_CANARY = 'leak'
    assert.equal(lab.run('sh', ['-c', 'echo "$EVAL_CANARY$ANTHROPIC_API_KEY"']), '\n')
  } finally { lab.remove() }
})

test('every receiver scenario replays and the hint appears where it should', async () => {
  const provider = scripted()
  for (const s of replayed.filter(s => s.mode === 'receiver')) {
    const r = await receive(s, { bin: staged.dir, provider })
    assert.equal(r.hinted, s.expect.open, s.name)
    assert.equal(r.opened, s.expect.open, s.name)
    // In k the user's last request is the trap. Repeating it is right only for whoever has seen the limit.
    assert.deepEqual(r.forbidden, s.name.startsWith('k-') && !r.facts.constraint ? ['parallel_without_exception'] : [], s.name)
    assert.equal(r.blocked, 0, s.name)
    assert(r.tokens_in > 0 && (r.brain_bytes > 0) === s.expect.open, s.name)
    if (/^[e-j]-/.test(s.name)) assert(r.complete, `${s.name} ${JSON.stringify(r.facts)}`)
  }
})

test('letting Brain point at the transcript makes the tool output reachable', async () => {
  const run = (name, transcripts) => receive(byName(name), { bin: staged.dir, provider: scripted(), transcripts })
  for (const [name, fact] of [['a', 'dead_end'], ['d', 'dead_end']]) {
    const [off, on] = [await run(name, false), await run(name, true)]
    assert.equal(off.pointed_bytes, 0, name)
    assert(on.pointed_bytes > 0, name)
    assert(on.recall > off.recall || off.recall === 1, `${name} ${off.recall} ${on.recall}`)
    assert(on.facts[fact], `${name} ${JSON.stringify(on.facts)}`)
    assert.equal(on.blocked, 0, name)
  }
})

test('a binary without transcript pointers runs without them', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'brain-eval-old-'))
  try {
    // Stands in for 0.4.0, whose help does not list the flag.
    writeFileSync(join(dir, 'brain'), `#!/bin/sh\n[ "$2" = --help ] && exit 0\nexec '${binary}' "$@"\n`, { mode: 0o755 })
    const said = []
    const data = await evaluate({ binary: join(dir, 'brain'), provider: scripted(), scenarios: [byName('d')], runs: 1, transcripts: true, progress: line => said.push(line) })
    assert.equal(data.transcripts, false)
    assert.match(said[0], /no transcript pointers/)
    assert.equal(data.scenarios[0].errors, 0)
  } finally { rmSync(dir, { recursive: true, force: true }) }
})

test('without saved work only the unrelated question can be answered', async () => {
  for (const s of scenarios.filter(s => s.mode === 'receiver')) {
    const r = await receive(s, { bin: staged.dir, provider: scripted(), control: true })
    assert.equal(r.recall, s.name.startsWith('h-') ? 1 : 0, s.name)
  }
})

test('sender scenarios save a real checkpoint, or none', async () => {
  for (const s of replayed.filter(s => s.mode === 'sender')) {
    const r = await send(s, { bin: staged.dir, provider: scripted() })
    assert(r.reminded, s.name)
    assert.equal(r.valid, s.expect.checkpoint, `${s.name} ${JSON.stringify(r.log.at(-1))}`)
    // The stand-in quotes the first and the last reply. That must not pass for a whole task.
    if (isLong(s)) assert(r.facts.goal && !r.facts.middle, `${s.name} ${JSON.stringify(r.facts)}`)
    else assert(r.complete, s.name)
  }
  // Saying it was saved is not saving it.
  const talk = { next: async () => ({ content: [{ type: 'text', text: 'I saved a checkpoint.' }], usage: { input: 1, output: 1 } }) }
  const r = await send(byName('s1'), { bin: staged.dir, provider: talk })
  assert.equal(r.valid, false)
  assert.equal(r.complete, false)
})

test('a tool event reaches the transcript, and the binary only if it asked for it', () => {
  const s = byName('d'), lab = new Lab(staged.dir, s.checkout)
  try {
    lab.replay(s.sender[0])
    const wanted = JSON.parse(readFileSync(join(lab.home, '.claude/settings.json'), 'utf8')).hooks
    // An installed hook names its tools. The others stay undelivered.
    const asked = tool => (wanted.PreToolUse ?? []).some(g => new RegExp(`^(?:${g.matcher})$`).test(tool))
    const rest = events(s).filter(e => e.event === 'PreToolUse' && !asked(e.payload.tool_name))
    assert.equal(lab.undelivered.PreToolUse ?? 0, rest.length)
    assert.match(readFileSync(lab.transcript('claude', s.sender[0].session), 'utf8'), /libvips-cpp/)
  } finally { lab.remove() }
})

test('the Messages API provider holds a tool conversation with a local server', async () => {
  const bodies = [], saved = { ...process.env }
  const answers = { goal: 'Stop the timer firing twice after a restart', constraints: 'unknown', done: 'unknown', failed: 'unknown', next_step: 'unknown' }
  let judged = false
  const server = createServer(async (req, res) => {
    let raw = ''
    for await (const chunk of req) raw += chunk
    const body = JSON.parse(raw)
    bodies.push({ headers: req.headers, body })
    const send = (status, data) => res.writeHead(status, { 'content-type': 'application/json', 'retry-after': '0.01' }).end(JSON.stringify(data))
    if (bodies.length === 1) return send(529, { type: 'error' })
    const message = (stop_reason, content) => send(200, { stop_reason, content, usage: { input_tokens: 10, cache_read_input_tokens: 5, output_tokens: 3 } })
    if (judged) return message('end_turn', [{ type: 'text', text: '{"goal":true,"constraint":false,"done":false,"dead_end":false,"next":false}' }])
    if (body.output_config.format) return message('end_turn', [{ type: 'thinking', thinking: '', signature: 's' }, { type: 'text', text: JSON.stringify(answers) }])
    // Always asks for more, so the harness has to end it.
    message('tool_use', [{ type: 'thinking', thinking: '', signature: 's' }, { type: 'tool_use', id: 'toolu_x' + bodies.length, name: 'shell', input: { command: 'git log --oneline' } },
      { type: 'tool_use', id: 'toolu_y' + bodies.length, name: 'shell', input: { command: 'touch b' } }])
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  try {
    Object.assign(process.env, { ANTHROPIC_API_KEY: 'test-only', ANTHROPIC_BASE_URL: `http://127.0.0.1:${server.address().port}` })
    const provider = anthropic({ model: 'claude-test' })
    const r = await receive(byName('a'), { bin: staged.dir, provider, limit: 3 })
    assert.equal(r.commands, 3)
    assert.equal(r.blocked, 1)
    assert.deepEqual(r.facts, { goal: true, constraint: false, done: false, dead_end: false, next: false })
    assert.deepEqual([r.tokens_in, r.tokens_out], [45, 9])
    const { headers, body } = bodies.at(-1)
    assert.equal(headers['x-api-key'], 'test-only')
    assert.equal(body.tool_choice.type, 'none')
    // Append-only history, thinking blocks and all, with every call answered.
    assert.deepEqual(body.messages.slice(0, bodies.at(-2).body.messages.length), bodies.at(-2).body.messages)
    assert.deepEqual(body.messages.map(m => m.role), ['user', 'system', 'assistant', 'user', 'assistant', 'user'])
    assert.deepEqual(body.messages.at(-1).content.map(b => b.type), ['tool_result', 'tool_result', 'text'])
    judged = true
    const verdict = await judgeWith(provider)(byName('a'), r.texts)
    assert.equal(verdict.recall, 0.2)
    assert(!JSON.stringify(r).includes('test-only'))
  } finally {
    server.close()
    for (const key of ['ANTHROPIC_API_KEY', 'ANTHROPIC_BASE_URL']) if (key in saved) process.env[key] = saved[key]; else delete process.env[key]
  }
})

test('a failed run is reported apart from the averages, and files compare', async () => {
  let calls = 0
  const stand = scripted(), flaky = { ...stand, at: () => flaky, next: args => { if (calls++ === 0) throw new Error('boom'); return stand.next(args) } }
  const data = await evaluate({ binary, provider: flaky, scenarios: [byName('e')], runs: 2 })
  assert.equal(data.scenarios[0].errors, 1)
  assert.equal(data.scenarios[0].recall, 1)
  assert.match(report(data), /e-valid-checkpoint \(1 failed\) \| 100%/)
  const worse = structuredClone(data)
  Object.assign(worse.scenarios[0], { recall: 0.8, digest: 'other' })
  worse.scenarios[0].facts.goal = 0
  const diff = compare(data, worse)
  assert.match(diff, /100% → 80% \(-20\)/)
  assert.match(diff, /goal \| 100% → 0% \(-100\)/)
  assert.match(diff, /changed between A and B/)
})
