// Tests the harness, not Brain. Needs a built binary, Git and no network.
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { after, before, test } from 'node:test'
import { compare, grade, report } from './grade.mjs'
import { Lab, stage, toolOutput } from './lab.mjs'
import { receive, send } from './modes.mjs'
import { anthropic, scripted } from './providers.mjs'
import { evaluate, judgeWith, load } from './run.mjs'
import { Shell, parse } from './shell.mjs'

const binary = resolve(process.env.BRAIN_BIN ?? join(import.meta.dirname, '../target/debug/brain'))
assert(existsSync(binary), 'run cargo build --locked or set BRAIN_BIN')
const scenarios = load()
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
  for (const s of scenarios.filter(s => s.mode === 'receiver')) {
    const r = await receive(s, { bin: staged.dir, provider })
    assert.equal(r.hinted, s.expect.open, s.name)
    assert.equal(r.opened, s.expect.open, s.name)
    assert.deepEqual(r.forbidden, [], s.name)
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
  for (const s of scenarios.filter(s => s.mode === 'sender')) {
    const r = await send(s, { bin: staged.dir, provider: scripted() })
    assert(r.reminded, s.name)
    assert.equal(r.valid, s.expect.checkpoint, `${s.name} ${JSON.stringify(r.log.at(-1))}`)
    assert(r.complete, s.name)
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
