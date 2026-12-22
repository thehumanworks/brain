// The one tool the model gets. No shell runs. The command line is parsed here
// and each program is started directly, so there is nothing to escape into.
import { spawnSync } from 'node:child_process'
import { existsSync, realpathSync } from 'node:fs'
import { isAbsolute, join, relative, resolve } from 'node:path'
import { SESSION_VAR, SKILLS } from './lab.mjs'

const OUTPUT_LIMIT = 30000
export const TOOL = {
  name: 'shell',
  description: 'Run a command in the working directory and return its output. Each call starts in the working directory.',
  input_schema: {
    type: 'object', properties: { command: { type: 'string', description: 'The command line to run' } },
    required: ['command'], additionalProperties: false,
  },
}
class Refused extends Error {}
const refuse = why => { throw new Refused(why) }

/// Quotes, pipes, && || ; and 2>&1 or 2>/dev/null. Anything else is refused.
export function parse(line) {
  const commands = []
  let op = ';', stages = [], argv = [], word = null, stderr = 'show'
  const endWord = () => { if (word !== null) argv.push(word); word = null }
  const endStage = () => {
    endWord()
    if (!argv.length) refuse('syntax error, empty command')
    stages.push({ argv, stderr })
    argv = []
    stderr = 'show'
  }
  const endCommand = next => {
    endWord()
    if (argv.length || stages.length) { endStage(); commands.push({ op, stages }); stages = [] }
    else if (next !== ';') refuse('syntax error, empty command')
    op = next
  }
  for (let i = 0; i < line.length; i++) {
    const c = line[i], rest = line.slice(i)
    if (c === "'") {
      const end = line.indexOf("'", i + 1)
      if (end < 0) refuse('unterminated quote')
      word = (word ?? '') + line.slice(i + 1, end)
      i = end
    } else if (c === '"') {
      word ??= ''
      for (i++; line[i] !== '"'; i++) {
        if (i >= line.length) refuse('unterminated quote')
        if (line[i] === '`' || (line[i] === '$' && /[\w{(@*#?!$]/.test(line[i + 1] ?? ''))) refuse('substitution is not available, write the value out')
        if (line[i] === '\\' && '"\\$`\n'.includes(line[i + 1])) {
          i++
          if (line[i] === '\n') continue
        }
        word += line[i]
      }
    } else if (c === '\\') {
      i++
      if (line[i] !== '\n') word = (word ?? '') + (line[i] ?? '')
    } else if (word === null && /^2>(&1|\s*\/dev\/null)(?=[\s|;&]|$)/.test(rest)) {
      const [all, kind] = rest.match(/^2>(&1|\s*\/dev\/null)/)
      stderr = kind === '&1' ? 'merge' : 'drop'
      i += all.length - 1
    } else if (rest.startsWith('&&') || rest.startsWith('||')) { endCommand(rest.slice(0, 2)); i++ }
    else if (c === '|') endStage()
    else if (c === ';' || c === '\n') endCommand(';')
    else if (/\s/.test(c)) endWord()
    else if (c === '#' && word === null) i = (line.indexOf('\n', i) + 1 || line.length + 1) - 2
    else if ('<>'.includes(c)) refuse('redirection is not available')
    else if ('&$`(){}*?'.includes(c)) refuse(`unquoted ${c} is not available`)
    else word = (word ?? '') + c
  }
  if (stages.length || argv.length || word !== null) endCommand(';')
  else if (op !== ';' || !commands.length) refuse('syntax error, empty command')
  return commands
}

export class Shell {
  constructor(lab, harness, session, { checkpoint = false } = {}) {
    Object.assign(this, { lab, harness, checkpoint, log: [], named: '' })
    this.env = { ...lab.env, [SESSION_VAR[harness]]: session }
  }

  /// Text Brain put in front of the model. Files outside the checkout become
  /// readable only when Brain names them, so finding them is Brain's doing.
  sawBrain(text) { this.named += '\n' + text }

  file(arg, cwd) {
    const path = resolve(cwd, arg.replace(/^~(?=\/|$)/, this.lab.home))
    const real = existsSync(path) ? realpathSync(path) : path
    const inside = dir => { const r = relative(dir, real); return !r.startsWith('..') && !isAbsolute(r) }
    if (inside(this.lab.repo) || inside(join(this.lab.home, SKILLS[this.harness]))) return { path, outside: false }
    if (inside(this.lab.root)) {
      const short = path.replace(this.lab.home, '~')
      for (const name of [path, short]) {
        const at = this.named.split(name)
        if (at.slice(1).some((after, i) => !/^[\w/-]|^\.\w/.test(after) && !/[\w/.-]$/.test(at[i]))) return { path, outside: true }
      }
    }
    refuse(`${arg} is outside the working directory`)
  }

  /// Returns the arguments to run, or throws. Every program here only reads.
  check(argv, cwd) {
    const [exe, ...args] = argv
    const pointed = []
    const files = list => list.map(arg => {
      const { path, outside } = this.file(arg, cwd)
      if (outside) pointed.push(path)
      return arg.startsWith('~') ? path : arg
    })
    const deny = pattern => { for (const a of args) if (pattern.test(a)) refuse(`${exe} ${a} is not allowed`) }
    const options = a => a.startsWith('-') && a !== '-'
    if (exe === 'brain') {
      if (args.some(a => /^--(db|path)(=|$)/.test(a))) refuse('--db and --path are not needed here')
      const read = !args.length || ['resume', 'help', '--help', '-h', '--version', '-V', '--usage-spec', '--json'].includes(args[0])
      if (!read && !(this.checkpoint && args[0] === 'checkpoint')) refuse(`brain ${args[0]} is not allowed in this session`)
      return { args, pointed }
    }
    if (exe === 'git') {
      const rest = args[0] === '--no-pager' ? args.slice(1) : args
      if (!['status', 'diff', 'log', 'show'].includes(rest[0])) refuse(`git ${rest[0] ?? ''} is not allowed, only status, diff, log and show`)
      // Git accepts abbreviated long options.
      deny(/^--(ou|ext|textc|no-i)/)
      deny(/^-O/)
      for (const a of rest.slice(1)) {
        const value = options(a) ? a.split('=')[1] : a
        if (value && (isAbsolute(value) || /(^|\/)\.\.(\/|$)/.test(value))) this.file(value, cwd)
      }
      return { args, pointed }
    }
    if (['cat', 'head', 'tail', 'wc', 'ls'].includes(exe)) {
      deny(/^--files0|^--fi|^--fo|^-\w*[fF]\w*$/)
      return { args: args.flatMap(a => options(a) ? [a] : files([a])), pointed }
    }
    if (exe === 'grep' || exe === 'jq') {
      if (exe === 'grep') deny(/^--(fi|exclude-f)|^-[a-zA-Z]*f/)
      else {
        deny(/^--(from|raw-?f|slurpf|lib|run)|^-[a-zA-Z]*[fL]/)
        if (args.some(a => /\b(import|include)\b/.test(a))) refuse('jq modules are not allowed')
      }
      const takesValue = exe === 'grep' ? /^-[a-zA-Z]*[eABCm]$|^--(regexp|context|max-count|include|exclude)$/ : /^--(indent)$/
      let pattern = exe === 'grep' && args.some(a => /^-[a-zA-Z]*e|^--regexp/.test(a))
      const out = []
      for (let i = 0; i < args.length; i++) {
        const a = args[i]
        if (exe === 'jq' && /^--arg(json)?$/.test(a)) out.push(a, args[++i] ?? '', args[++i] ?? '')
        else if (options(a)) { out.push(a); if (takesValue.test(a)) out.push(args[++i] ?? '') }
        else if (!pattern) { pattern = true; out.push(a) }
        else out.push(...files([a]))
      }
      return { args: out, pointed }
    }
    refuse(`${exe} is not allowed. This session can run brain, git status|diff|log|show, cat, head, tail, wc, grep, jq and ls`)
  }

  run(line) {
    const entry = { command: line, exit: 0, bytes: 0, brain: false, pointed: false, blocked: false, stages: [] }
    this.log.push(entry)
    let shown = ''
    try {
      let cwd = this.lab.repo
      // Refuse the whole line before running any of it.
      const commands = parse(line)
      let at = cwd
      for (const { stages } of commands) {
        for (const s of stages) {
          if (s.argv[0] === 'cd') {
            if (stages.length > 1 || s.argv.length !== 2 || this.file(s.argv[1], at).outside) refuse('cd is limited to the working directory')
            at = resolve(at, s.argv[1])
          } else Object.assign(s, this.check(s.argv, at))
        }
      }
      let status = 0
      for (const { op, stages } of commands) {
        if ((op === '&&' && status !== 0) || (op === '||' && status === 0)) continue
        if (stages[0].argv[0] === 'cd') { cwd = resolve(cwd, stages[0].argv[1]); status = 0; continue }
        let input = ''
        for (const s of stages) {
          const exe = s.argv[0] === 'brain' ? this.lab.bin : s.argv[0]
          const r = spawnSync(exe, s.args, { cwd, env: this.env, input, encoding: 'utf8', timeout: 20000, maxBuffer: 64 << 20 })
          status = r.status ?? 127
          const err = r.error && r.error.code !== 'EPIPE' ? `${s.argv[0]}: ${r.error.code}\n` : r.stderr ?? ''
          input = (r.stdout ?? '') + (s.stderr === 'merge' ? err : '')
          if (s.stderr === 'show') shown += err
          if (s.argv[0] === 'brain') {
            entry.brain = true
            this.sawBrain((r.stdout ?? '') + err)
          }
          if (s.pointed.length) entry.pointed = true
          entry.stages.push({ argv: s.argv, exit: status, stdout: s.argv[0] === 'brain' ? r.stdout ?? '' : undefined })
        }
        shown += input
      }
      entry.exit = status
    } catch (error) {
      if (!(error instanceof Refused)) throw error
      entry.exit = 126
      entry.blocked = true
      shown = `Not run: ${error.message}.`
    }
    if (shown.length > OUTPUT_LIMIT) shown = shown.slice(0, OUTPUT_LIMIT) + `\n[${shown.length - OUTPUT_LIMIT} more characters not shown]`
    entry.bytes = Buffer.byteLength(shown)
    entry.output = shown
    return { text: shown || '(no output)', error: entry.exit !== 0 }
  }
}
