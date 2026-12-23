// Run via scripts/test-clients only. The host supplies the client executables.
// Everything else, including each checkout, its trust settings and the provider,
// lives under a fresh temporary directory or an isolated loopback interface.
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { networkInterfaces } from 'node:os'
import { dirname } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { stripVTControlCharacters as clean } from 'node:util'
import { stream } from './stream.mjs'

assert.equal(process.pid, 1, 'use scripts/test-clients in a fresh PID namespace')
assert.deepEqual(Object.keys(networkInterfaces()), ['lo'], 'use scripts/test-clients')
const [root, binary, claude, codex, pi] = process.argv.slice(2)
assert.match(root, /^\/[a-zA-Z0-9_./-]+$/)
const clients = { claude, codex, pi }
const args = {
  claude: '--model claude-sonnet-4-6 --permission-mode default',
  codex: '--no-alt-screen',
  pi: '--model test/fixture --offline',
}
const request = 'Investigate the timeout in the retry fixture.'
const answer = 'Reproduced the timeout on fixture seven.'
const correction = 'Stop rollout. Reproduce the timeout first.'
const confirmed = 'Read the fixture handover.'
const other = 'Describe the setup in the readme.'
const question = 'Which of the two should I continue?'
const choice = 'The one about the timeout, please.'
const batch = 'Inspect fixture eight in batch mode.'
const reminder = 'use the brain-checkpoint skill.'
const testedBatch = new Set()
// What each client is made to do before it answers, and what it tells Brain.
const secret = 'Text of the new file.'
const hangs = 'tail -f /dev/null'
const did = {
  claude: ['Write made.txt ok', 'Bash printf ok ok unknown', 'Bash false failed 1'],
  codex: ['apply_patch made.txt ok', 'Bash printf ok ended unknown', 'Bash false ended unknown'],
  pi: ['write made.txt ok', 'bash printf ok ok 0', 'bash false failed 1'],
}

async function pair(from, to, { crash = false, menu = false } = {}) {
  const home = mkdtempSync(root + '/home-')
  const cwd = home + '/checkout'
  const env = {
    HOME: home, USER: 'test', TMPDIR: home + '/tmp', SHELL: '/bin/bash', LANG: 'C.UTF-8',
    TERM: 'xterm-256color', PATH: `${home}:${dirname(process.execPath)}:/usr/bin:/bin`,
    ANTHROPIC_API_KEY: 'fake', CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1',
    DISABLE_AUTOUPDATER: '1', PI_OFFLINE: '1',
  }
  // The journal needs to be writable for single-use opens in Codex's sandbox.
  const db = env.TMPDIR + '/fixture'
  const run = (bin, ...args) => execFileSync(bin, args, { cwd, env, encoding: 'utf8', timeout: 5000 })
  const brain = (...args) => run(home + '/brain', '--db', db, ...args)
  const write = (file, data) => {
    mkdirSync(dirname(home + file), { recursive: true })
    writeFileSync(home + file, typeof data === 'string' ? data : JSON.stringify(data))
  }
  mkdirSync(cwd)
  mkdirSync(env.TMPDIR)
  copyFileSync(binary, home + '/brain')
  run('git', 'init', '-q')
  run('git', '-c', 'user.name=Test', '-c', 'user.email=test@example.test', 'commit', '--allow-empty', '-qm', 'start')
  // Once per source client, let Brain record where the client keeps its session.
  const pointed = !testedBatch.has(from)
  brain('install', '--claude', '--codex', '--pi', '--here', ...pointed ? ['--transcripts'] : [])

  // The scripted sender may write its file and run its commands. Nothing else.
  write('/checkout/.claude/settings.local.json', {
    permissions: { allow: ['Write', 'Bash(printf:*)', 'Bash(false)', 'Bash(tail:*)'] },
  })
  const steps = [{ file: cwd + '/made.txt', content: secret }, 'printf ok', 'false']

  let agent, failure, opened, command, awaitingCorrection, task, entry, picked
  const server = createServer(async (req, res) => {
    try {
      const parts = []
      for await (const chunk of req) parts.push(chunk)
      const body = JSON.parse(Buffer.concat(parts).toString() || '{}')
      // Clients also ask for session titles. Only agent turns have tools.
      if (!body.tools?.length) return stream(res, agent, body.model, 'Fixture')
      const input = JSON.stringify(body.messages ?? body.input)
      if (agent === from) {
        assert(!input.includes('resume --open h.'))
        const reminders = input.split(reminder).length - 1
        if (input.includes(batch)) {
          assert.equal(reminders, 0, 'batch sessions are not captured')
          return stream(res, agent, body.model, 'Fixture eight inspected.')
        }
        assert(input.includes(request))
        assert.equal(reminders, 1, 'expected one checkpoint reminder per session')
        if (crash && input.includes(correction)) {
          // Leave the second request in a command until the source is killed.
          awaitingCorrection = true
          return stream(res, agent, body.model, '', hangs)
        }
        if (steps.length) return stream(res, agent, body.model, '', steps.shift())
        return stream(res, agent, body.model, answer)
      }
      if (!command) {
        assert(![request, answer, correction].some(s => input.includes(s)), 'prose leaked into prompt')
        const ref = input.match(/\bh\.[0-9a-f]{32}\b/)?.[0]
        assert(ref, 'missing pointer')
        // Reconstruct the only permitted command. Never run model-supplied text.
        command = `brain --db ${db} resume --open ${ref} --json`
        assert(input.includes(command), 'wrong database or command')
        return stream(res, agent, body.model, '', command)
      }
      const last = (body.messages ?? body.input).at(-1)
      const output = last.output ?? (Array.isArray(last.content) ? last.content : []).find(block => block.type === 'tool_result')?.content
      const note = JSON.parse(output?.match(/\{".*\}/)?.[0] ?? 'null')
      if (menu && !entry) {
        assert.equal(note?.kind, 'choose', output)
        assert.equal(note.count, 2)
        entry = note.options.find(o => o.task === task)
        assert.equal(entry.goal, request)
        assert.match(entry.open, /^brain --db \S+ resume --open h\.[0-9a-f]{32} --json$/)
        assert(entry.open.includes(` ${db} `))
        return stream(res, agent, body.model, question)
      }
      if (menu && !picked) {
        assert(input.includes(choice))
        picked = true
        return stream(res, agent, body.model, '', entry.open)
      }
      assert.equal(note?.source, from, output)
      assert.equal(note.kind, crash ? 'review' : 'draft')
      assert.equal(note.latest_request, crash ? correction : request)
      assert.equal(note.reported_reply, crash ? undefined : answer)
      if (crash) {
        assert.equal(note.status, 'pending')
        assert.equal(note.next_step, null)
        assert.equal(note.first_request, request)
      }
      assert.deepEqual(note.files_edited, ['made.txt'])
      assert.deepEqual(note.last_command, crash ? { command: hangs, phase: 'started' } : undefined)
      assert(note.turn)
      opened = true
      stream(res, agent, body.model, confirmed)
    } catch (err) {
      failure = err
      res.end()
    }
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const url = env.ANTHROPIC_BASE_URL = 'http://127.0.0.1:' + server.address().port
  write('/.claude.json', {
    hasCompletedOnboarding: true, theme: 'dark', projects: { [cwd]: { hasTrustDialogAccepted: true } },
    customApiKeyResponses: { approved: ['fake'] },
  })
  write('/.pi/agent/models.json', {
    providers: { test: { baseUrl: url, api: 'anthropic-messages', apiKey: 'fake', models: [{ id: 'fixture' }] } },
  })
  write('/.codex/config.toml', `model_provider = "mock"
model = "gpt-5.4"
check_for_update_on_startup = false
[model_providers.mock]
name = "Mock"
base_url = "${url}/v1"
wire_api = "responses"
[projects."${cwd}"]
trust_level = "trusted"
`)

  async function turn(name, prompt, result) {
    agent = name
    const script = `stty cols 150 rows 40; echo $$ > "$HOME/client.pid"; exec "$CLIENT" ${args[name]} "$PROMPT"`
    const child = spawn('script', ['-qefc', script, '/dev/null'], {
      cwd, env: { ...env, CLIENT: clients[name], PROMPT: prompt },
    })
    const closed = once(child, 'close')
    let log = '', trusted = false, approved = false, corrected = false, answered = false, killed = false
    child.stdout.on('data', data => {
      const raw = data.toString()
      if (raw.includes('\x1b[6n')) child.stdin.write('\x1b[1;1R')
      if (raw.includes('\x1b[c')) child.stdin.write('\x1b[?1;2c')
      log = (log + clean(raw)).slice(-3000)
      // Only this generated home with six freshly installed Brain hooks.
      if (name === 'codex' && !trusted && log.includes('6 hooks are new') && log.includes('Trust all and continue')) {
        trusted = true
        setTimeout(() => child.stdin.write('2\r'), 200)
      }
      // Claude's one-time approval for the fixed lookup in this fixture.
      if (name === 'claude' && command && !approved && log.includes('Bash command') && log.includes('1. Yes')) {
        approved = true
        setTimeout(() => child.stdin.write('\r'), 300)
      }
    })
    try {
      for (let i = 0; i < 160 && child.exitCode == null; i++) {
        await sleep(125)
        if (failure) throw failure
        if (name === to && entry && !answered) {
          answered = true
          await sleep(800)
          child.stdin.write(choice)
          await sleep(400)
          child.stdin.write('\r')
        }
        const [row] = JSON.parse(brain('resume', '--json'))
        if (corrected && awaitingCorrection && row?.status === 'pending') {
          // The list names a note by its first request, not by the correction.
          assert.equal(row.goal, request)
          const { last_command } = JSON.parse(brain('resume', row.task, '--json'))
          if (last_command?.phase !== 'started') continue
          const pid = Number(readFileSync(home + '/client.pid', 'utf8'))
          assert(Number.isInteger(pid) && pid > 1)
          process.kill(pid, 'SIGKILL')
          killed = true
          return
        }
        if (row?.status !== 'answered' || corrected) continue
        const note = JSON.parse(brain('resume', row.task, '--json'))
        if (note.reported_reply !== result) continue
        if (name !== from || !crash) return
        corrected = true
        await sleep(400)
        child.stdin.write(correction)
        await sleep(400)
        child.stdin.write('\r')
      }
      assert.fail(`${name} did not finish. ${log}`)
    } finally {
      if (!killed && child.exitCode == null) {
        child.stdin.write('\x03')
        await sleep(80)
        child.stdin.write('\x03')
      }
      const timeout = setTimeout(() => child.kill(), 1000)
      await closed
      clearTimeout(timeout)
    }
  }
  try {
    await turn(from, request, answer)
    ;[{ task }] = JSON.parse(brain('resume', '--json'))
    if (pointed) {
      const [file, ...others] = JSON.parse(brain('resume', task, '--transcript', '--json')).transcripts
      assert.equal(others.length, 0)
      assert.equal(file.client, from)
      assert(file.path.startsWith(home + '/') && existsSync(file.path), file.path)
      assert(file.exists && file.size > 0 && file.size >= file.recorded_size, JSON.stringify(file))
      assert(readFileSync(file.path, 'utf8').includes(request), 'not the session of this request')
      console.log(`PASS ${from}  session file is where Brain says`)
    }
    const story = brain('resume', task, '--timeline', '--json')
    const seen = JSON.parse(story).timeline.filter(e => e.type === 'tool')
    assert.deepEqual(seen.map(e => [e.tool, e.command ?? e.files.join(), e.phase, e.exit].filter(v => v != null).join(' ')).slice(0, 3), did[from])
    assert(!story.includes(secret))
    // Without the trail, only what the end of the first turn saved is left.
    const trails = readdirSync(dirname(db)).filter(name => name.includes('.trail-')).map(name => `${dirname(db)}/${name}`)
    assert(trails.length)
    for (const path of trails) renameSync(path, path.replace('.trail-', '.aside-'))
    const [first] = JSON.parse(brain('resume', task, '--turns', '1', '--json')).timeline
    for (const path of trails) renameSync(path.replace('.trail-', '.aside-'), path)
    assert.equal(first.reply, answer)
    assert.deepEqual(first.did.files, ['made.txt'])
    assert.equal(first.did.commands, did[from].filter(line => /bash/i.test(line)).length)
    assert(did[from].some(line => line.includes(first.did.last[0].command)), JSON.stringify(first.did))
    if (!testedBatch.has(from)) console.log(`PASS ${from}  saved what it did with its turn`)
    // Run batch mode only after trusting this client's hooks interactively.
    if (!testedBatch.has(from)) {
      const before = brain('resume', '--json')
      const flags = from === 'codex' ? ['exec'] : [...args[from].split(' '), '-p']
      const child = spawn(clients[from], [...flags, batch], {
        cwd, env, stdio: ['ignore', 'pipe', 'ignore'], timeout: 20000,
      })
      let reply = ''
      child.stdout.on('data', data => { reply += data })
      const [code] = await once(child, 'close')
      assert.equal(code, 0, from + ' batch mode')
      assert(reply.includes('Fixture eight inspected.'))
      assert.equal(brain('resume', '--json'), before, from + ' captured a noninteractive turn')
      testedBatch.add(from)
      console.log(`PASS ${from}  recorded its edit and commands`)
      console.log(`PASS ${from}  ignored batch turn`)
    }
    if (menu) {
      const event = { hook_event_name: 'UserPromptSubmit', session_id: 'other', cwd, turn_id: 'one', prompt: other }
      execFileSync(home + '/brain', ['--db', db, '_hook', 'codex'], { cwd, env, input: JSON.stringify(event) })
    }
    await turn(to, 'continue', confirmed)
    assert(opened)
    if (menu) {
      // The answer and the reply are on the chosen task, and on no third one.
      const rows = JSON.parse(brain('resume', '--json'))
      assert.deepEqual(rows.map(r => r.goal), [request, other])
      const { timeline } = JSON.parse(brain('resume', task, '--timeline', '--json'))
      assert.deepEqual(timeline.filter(e => e.type === 'turn').map(e => [e.request, e.reply]), [[request, answer], [choice, confirmed]])
    }
    console.log(`PASS ${from} -> ${to}  ${crash ? 'recovered correction after SIGKILL' : menu ? 'chose from a menu' : 'opened and answered'}`)
  } finally {
    server.close()
    server.closeAllConnections()
    // A fresh Codex home can contain hundreds of MB of local runtime files.
    rmSync(home, { recursive: true, force: true, maxRetries: 9 })
  }
}

for (const [name, client] of Object.entries(clients)) {
  const env = { HOME: root, PATH: dirname(process.execPath) + ':/usr/bin:/bin' }
  console.log(name, execFileSync(client, ['--version'], { cwd: root, env, encoding: 'utf8' }).trim())
}
for (const from in clients) {
  for (const to in clients) if (from !== to) await pair(from, to)
}
await pair('claude', 'codex', { crash: true })
await pair('claude', 'codex', { menu: true })
await pair('codex', 'pi', { menu: true })
