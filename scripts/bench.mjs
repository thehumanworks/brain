// Optional smoke benchmark. One fresh process per sample, warm filesystem.
// Build first with cargo build --release --locked.
import { strict as assert } from 'node:assert'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

const bin = resolve(process.env.BRAIN_BIN ?? 'target/release/brain')
const home = mkdtempSync(join(tmpdir(), 'brain-bench-'))
const cwd = join(home, 'fixture')
const env = { HOME: home, PATH: process.env.PATH }
const results = new Map()
function run(exe, args, input, extra = {}) {
  return execFileSync(exe, args, {
    cwd, env: { ...env, ...extra }, input, encoding: 'utf8', timeout: 5000,
  })
}

function measure(key, fn, sample) {
  const start = performance.now()
  const result = fn()
  if (sample >= 0) {
    if (!results.has(key)) results.set(key, [])
    results.get(key).push(performance.now() - start)
  }
  return result
}

try {
  mkdirSync(cwd)
  writeFileSync(join(cwd, 'retry.txt'), 'timeout')
  run('git', ['init', '-q'])
  run('git', ['add', 'retry.txt'])
  run('git', ['-c', 'user.name=Test', '-c', 'user.email=test@example.test', 'commit', '-qm', 'init'])
  run(bin, ['install', '--here'])
  run(bin, ['checkpoint', 'retries', '--goal', 'Fix retry timer', '--progress', 'Test fails',
    '--next', 'Inspect timer', '--file', 'retry.txt'])
  for (let i = -3; i < 60; i++) {
    const session_id = 'sample-' + i
    const hook = (hook_event_name, fields) => measure(hook_event_name, () =>
      run(bin, ['_hook', 'codex'], JSON.stringify({ cwd, hook_event_name, session_id, ...fields })), i)
    const read = measure('resume', () => run(bin, ['resume', 'retries', '--json']), i)
    assert.equal(JSON.parse(read).kind, 'checkpoint')
    hook('SessionStart', { source: 'startup' })
    const hint = JSON.parse(hook('UserPromptSubmit', { prompt: 'continue', turn_id: 't' }))
    const ref = hint.hookSpecificOutput.additionalContext.match(/h\.[0-9a-f]{32}/)[0]
    const note = measure('open', () => run(bin, ['resume', '--open', ref, '--json'], undefined,
      { CODEX_THREAD_ID: session_id }), i)
    assert.equal(JSON.parse(note).task, 'retries')
    hook('Stop', { turn_id: 't', last_assistant_message: 'Checked the timer.' })
  }
  const report = {}
  for (const [label, times] of results) {
    times.sort((a, b) => a - b)
    const rank = p => Number(times[Math.ceil(p * times.length) - 1].toFixed(2))
    report[label] = { trials: times.length, median_ms: rank(0.5), p95_ms: rank(0.95) }
  }
  console.log(JSON.stringify(report, null, 2))
} finally {
  rmSync(home, { recursive: true, force: true })
}
