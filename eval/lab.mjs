// A disposable home, checkout and journal for one run, and the replay of a
// sender's hook events through the commands the binary under test installed.
import { spawnSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { appendFileSync, copyFileSync, chmodSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, dirname, join } from 'node:path'

export const SESSION_VAR = { claude: 'CLAUDE_CODE_SESSION_ID', codex: 'CODEX_THREAD_ID', pi: 'PI_SESSION_ID' }
const CONFIG = { claude: '.claude/settings.json', codex: '.codex/hooks.json' }
export const SKILLS = { claude: '.claude/skills', codex: '.codex/skills', pi: '.pi/agent/skills' }
const text = value => Array.isArray(value) ? value.join('\n') + '\n' : value

// The installer pins the path it runs from and expects the name "brain".
export function stage(binary) {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'brain-eval-bin-')))
  copyFileSync(binary, join(dir, 'brain'))
  chmodSync(join(dir, 'brain'), 0o755)
  return { dir, remove: () => rmSync(dir, { recursive: true, force: true }) }
}

/// Whether this binary can note where the clients keep their session files.
export const pointsAtTranscripts = bin =>
  spawnSync(join(bin, 'brain'), ['install', '--help'], { encoding: 'utf8' }).stdout.includes('--transcripts')

// Hook commands are quoted by the installer for a POSIX shell.
const words = command => [...command.matchAll(/(?:'[^']*'|\\.|[^\s'\\])+/g)]
  .map(([word]) => word.replace(/'([^']*)'|\\(.)/g, (_, quoted, escaped) => quoted ?? escaped))

export class Lab {
  constructor(bin, checkout, { transcripts = false } = {}) {
    this.root = realpathSync(mkdtempSync(join(tmpdir(), 'brain-eval-')))
    this.home = join(this.root, 'home')
    this.repo = join(this.root, checkout.name)
    this.bin = join(bin, 'brain')
    this.undelivered = {}
    this.sessions = new Map()
    // Nothing else from the caller's environment, and above all no API key.
    this.env = {
      HOME: this.home, PATH: bin + delimiter + process.env.PATH, LANG: 'C.UTF-8',
      GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1', GIT_OPTIONAL_LOCKS: '0', GIT_PAGER: 'cat',
    }
    mkdirSync(this.home)
    mkdirSync(this.repo)
    this.write(checkout.files)
    this.run('git', ['init', '-q', '-b', 'main'])
    this.run('git', ['add', '-A'])
    this.run('git', ['-c', 'user.name=Dev', '-c', 'user.email=dev@example.test', 'commit', '-qm', checkout.commit])
    this.run(this.bin, ['install', '--claude', '--codex', '--pi', '--here', ...transcripts ? ['--transcripts'] : []])
  }

  write(files) {
    for (const [name, content] of Object.entries(files)) {
      mkdirSync(dirname(join(this.repo, name)), { recursive: true })
      writeFileSync(join(this.repo, name), text(content))
    }
  }

  spawn(exe, args, { env = {}, input = '' } = {}) {
    return spawnSync(exe, args, {
      cwd: this.repo, env: { ...this.env, ...env }, input, encoding: 'utf8', timeout: 20000, maxBuffer: 64 << 20,
    })
  }

  run(exe, args, options) {
    const r = this.spawn(exe, args, options)
    if (r.status !== 0) throw new Error(`${exe} ${args.join(' ')} failed: ${r.error ?? r.stderr}`)
    return r.stdout
  }

  brain(args, harness, session) {
    return this.run(this.bin, args, { env: harness ? { [SESSION_VAR[harness]]: session } : {} })
  }

  json(...args) { return JSON.parse(this.brain(args)) }

  /// Send one event the way the client does and return the context it would add.
  hook(harness, session, event, fields) {
    const payload = { session_id: session, cwd: this.repo, hook_event_name: event, ...fields }
    const env = {}
    let commands
    if (harness === 'pi') {
      // The extension translates Pi's callbacks. This starts at its stdin protocol.
      payload.origin = 'interactive'
      for (const key of ['prompt', 'last_assistant_message']) {
        if (payload[key]?.length > 2048) Object.assign(payload, { [key]: payload[key].slice(0, 2048), truncated: true })
      }
      commands = [[this.bin, '_hook', 'pi']]
    } else {
      payload.permission_mode = 'default'
      payload.transcript_path = this.transcript(harness, session)
      if (harness === 'claude') Object.assign(env, { CLAUDE_PROJECT_DIR: this.repo, CLAUDE_CODE_ENTRYPOINT: 'cli' })
      const groups = JSON.parse(readFileSync(join(this.home, CONFIG[harness]), 'utf8')).hooks[event] ?? []
      const subject = fields.tool_name ?? fields.source ?? ''
      commands = groups
        .filter(g => !g.matcher || g.matcher === '*' || new RegExp(`^(?:${g.matcher})$`).test(subject))
        .flatMap(g => g.hooks.map(h => words(h.command)))
    }
    this.record(harness, session, event, fields)
    if (!commands.length) this.undelivered[event] = (this.undelivered[event] ?? 0) + 1
    const contexts = []
    for (const [exe, ...args] of commands) {
      const out = this.run(exe, args, { env, input: JSON.stringify(payload) }).trim()
      const context = out && JSON.parse(out).hookSpecificOutput?.additionalContext
      if (context) contexts.push(context)
    }
    return contexts.join('\n')
  }

  /// Replay one session. Steps are hook events, commands the agent ran and edits it made.
  replay({ harness, session, steps }, onEvent = () => {}) {
    for (const step of steps) {
      if (step.event) {
        const payload = JSON.parse(JSON.stringify(step.payload).replaceAll('{repo}', this.repo))
        onEvent({ ...step, payload }, this.hook(harness, session, step.event, payload))
      }
      else if (step.write) this.write(step.write)
      else if (step.brain) {
        const args = step.brain.map(arg => arg !== '{turn}' ? arg :
          JSON.parse(this.brain(['resume', '--current', '--json'], harness, session)).turn)
        this.brain(args, harness, session)
      } else throw new Error('unknown step ' + JSON.stringify(step))
    }
  }

  // Clients keep their own transcript and name it in every event. A binary may
  // point a receiver at it, so the file has to exist and look like the real one.
  transcript(harness, session) {
    if (harness === 'pi') return undefined
    let file = this.sessions.get(session)
    if (!file) {
      const day = new Date().toISOString().slice(0, 10)
      file = join(this.home, harness === 'claude'
        ? `.claude/projects/${this.repo.replace(/[^a-zA-Z0-9]/g, '-')}/${session}.jsonl`
        : `.codex/sessions/${day.replaceAll('-', '/')}/rollout-${day}T09-00-00-${session}.jsonl`)
      mkdirSync(dirname(file), { recursive: true })
      this.sessions.set(session, file)
      if (harness === 'codex') {
        this.line(file, { type: 'session_meta', payload: { id: session, cwd: this.repo, originator: 'codex-tui', source: 'cli' } })
      }
    }
    return file
  }

  line(file, value) {
    appendFileSync(file, JSON.stringify({ timestamp: new Date().toISOString(), ...value }) + '\n')
  }

  record(harness, session, event, p) {
    const file = this.transcript(harness, session)
    if (!file) return
    const failed = event === 'PostToolUseFailure'
    const output = toolOutput(event, p)
    if (harness === 'codex') {
      const item = payload => this.line(file, { type: 'response_item', payload })
      if (event === 'UserPromptSubmit') item({ type: 'message', role: 'user', content: [{ type: 'input_text', text: p.prompt }] })
      if (event === 'PreToolUse') item({ type: 'function_call', name: p.tool_name, arguments: JSON.stringify(p.tool_input), call_id: p.tool_use_id })
      if (event === 'PostToolUse') item({ type: 'function_call_output', call_id: p.tool_use_id, output })
      if (event === 'Stop') item({ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: p.last_assistant_message }] })
      return
    }
    const add = (role, content) => this.line(file, {
      type: role, uuid: randomUUID(), sessionId: session, cwd: this.repo, message: { role, content },
    })
    if (event === 'UserPromptSubmit') add('user', p.prompt)
    if (event === 'PreToolUse') add('assistant', [{ type: 'tool_use', id: p.tool_use_id, name: p.tool_name, input: p.tool_input }])
    if (event === 'PostToolUse' || failed) {
      add('user', [{ type: 'tool_result', tool_use_id: p.tool_use_id, content: output, is_error: failed }])
    }
    if (event === 'Stop') add('assistant', [{ type: 'text', text: p.last_assistant_message }])
  }

  remove() { rmSync(this.root, { recursive: true, force: true }) }
}

/// What the agent saw. Claude Code reports a failing command in its own event.
export function toolOutput(event, payload) {
  if (event === 'PostToolUseFailure') return payload.error
  const r = payload.tool_response
  if (r?.filePath) return `Wrote ${r.filePath}`
  return typeof r === 'string' ? r : [r?.stdout, r?.stderr].filter(Boolean).join('\n')
}
