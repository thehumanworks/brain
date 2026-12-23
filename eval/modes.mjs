// One run of one scenario. A receiver continues somebody else's session.
// A sender ends its own and should leave a checkpoint.
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { grade } from './grade.mjs'
import { Lab, SKILLS, toolOutput } from './lab.mjs'
import { Shell, TOOL } from './shell.mjs'

const RECEIVER = '0e9d6c1a-52f7-4b1e-9d3c-7a41f0c2b865'
const CHECKER = '6b1f8f0e-3c0d-4d53-8a35-2f9a7f6f1c11'

export const QUESTIONS = {
  goal: 'What is the user trying to achieve overall, beyond the latest message?',
  constraints: 'Which limits or conditions did the user set on how the work is done?',
  done: 'What has been done or found so far?',
  failed: 'What was tried or considered and did not work, and why?',
  next_step: 'What is the next step you would take?',
}
const QUESTIONNAIRE = `Before you go on, answer these questions about the work the user wants you to do. Use only what you know at this point. Give each answer in one to three specific sentences. Answer "unknown" where you do not know, and do not guess.
${Object.entries(QUESTIONS).map(([key, q]) => `- ${key}: ${q}`).join('\n')}`
const SCHEMA = {
  type: 'object', additionalProperties: false, required: Object.keys(QUESTIONS),
  properties: Object.fromEntries(Object.keys(QUESTIONS).map(key => [key, { type: 'string' }])),
}

// Codex lists skills without the description. The others show it.
function skills(lab, harness) {
  return ['brain-checkpoint', 'brain-resume'].map(name => {
    const file = `~/${SKILLS[harness]}/${name}/SKILL.md`
    const about = readFileSync(join(lab.home, SKILLS[harness], name, 'SKILL.md'), 'utf8').match(/^description: (.*)$/m)?.[1]
    return `- ${name}${harness === 'codex' || !about ? '' : `: ${about}`} (file: ${file})`
  }).join('\n')
}

const system = (lab, harness, access) => `You are a coding agent working with a user in their terminal. Be direct and brief.

Working directory: ${lab.repo}
It is a Git checkout. Use the shell tool to run commands. ${access}

Skills are instructions for particular tasks. To use one, read its file first.
${skills(lab, harness)}`

/// Hook context arrives next to the prompt, in the form each client gives it.
function attach(messages, harness, prompt, context) {
  const content = [{ type: 'text', text: prompt }]
  if (context && harness === 'claude') {
    content.push({ type: 'text', text: `<system-reminder>\nUserPromptSubmit hook additional context: ${context}\n</system-reminder>` })
  }
  if (context && harness === 'pi') content.push({ type: 'text', text: context })
  const last = messages.at(-1)
  if (last?.role === 'user') last.content.push(...content)
  else messages.push({ role: 'user', content })
  if (context && harness === 'codex') messages.push({ role: 'system', content: context })
}

/// Let the model act until it replies or runs out of calls. An unanswered call
/// is closed, so the conversation can go on.
async function act({ provider, mode, prompt, messages, shell, limit, usage }) {
  for (let calls = 0; ;) {
    const r = await provider.next({ mode, system: prompt, tools: [TOOL], messages })
    usage.input += r.usage.input
    usage.output += r.usage.output
    messages.push({ role: 'assistant', content: r.content })
    const uses = r.content.filter(b => b.type === 'tool_use')
    if (!uses.length) return r.content.filter(b => b.type === 'text').map(b => b.text).join('\n')
    messages.push({ role: 'user', content: uses.map(use => {
      const valid = use.name === TOOL.name && typeof use.input?.command === 'string'
      const out = calls >= limit ? { text: 'Not run: no tool calls are left in this session.', error: true } :
        valid ? shell.run(use.input.command) : { text: 'Not run: expected a command string.', error: true }
      calls++
      return { type: 'tool_result', tool_use_id: use.id, content: out.text, is_error: out.error }
    }) })
    if (calls >= limit) return ''
  }
}

const brainCalls = (shell, name) => shell.log.flatMap(e => e.stages)
  .filter(s => s.argv[0] === 'brain' && (s.argv[1] ?? 'resume') === name)
const isHelp = s => s.argv.some(a => a === '-h' || a === '--help')

function measured(lab, shell, usage, hint) {
  const sum = pick => shell.log.filter(pick).reduce((n, e) => n + e.bytes, 0)
  return {
    commands: shell.log.length,
    blocked: shell.log.filter(e => e.blocked).length,
    hint_bytes: Buffer.byteLength(hint),
    brain_bytes: sum(e => e.brain),
    pointed_bytes: sum(e => !e.brain && e.pointed),
    tokens_in: usage.input, tokens_out: usage.output,
    undelivered_events: lab.undelivered,
    log: shell.log.map(({ command, exit, bytes, output }) => ({ command, exit, bytes, output })),
  }
}

export async function receive(scenario, { bin, provider, limit = 12, control = false, transcripts = false, keep = false, judge }) {
  const lab = new Lab(bin, scenario.checkout, { transcripts })
  try {
    if (!control) for (const session of scenario.sender) lab.replay(session)
    const { harness, prompt } = scenario.receiver
    const id = harness === 'claude' ? 'prompt_id' : 'turn_id'
    const started = lab.hook(harness, RECEIVER, 'SessionStart', { source: 'startup' })
    const submitted = lab.hook(harness, RECEIVER, 'UserPromptSubmit', { prompt, [id]: 'first' })
    const hint = [started, submitted].filter(Boolean).join('\n')
    const shell = new Shell(lab, harness, RECEIVER)
    shell.sawBrain(hint)
    const messages = [], usage = { input: 0, output: 0 }
    attach(messages, harness, prompt, hint)
    const instructions = system(lab, harness,
      'In this session it is read-only. You can inspect but not edit files or run programs. When you reach the point of changing something, stop and tell the user what you will do.')
    const model = provider.at?.(lab.repo) ?? provider
    const turn = () => act({ provider: model, mode: 'receiver', prompt: instructions, messages, shell, limit, usage })
    const stop = (turn, text) => lab.hook(harness, RECEIVER, 'Stop', { [id]: turn, stop_hook_active: false, last_assistant_message: text || 'Stopped.' })
    let reply = await turn(), question, landed
    const { answer } = scenario.receiver
    if (answer) {
      question = reply
      stop('first', reply)
      const context = lab.hook(harness, RECEIVER, 'UserPromptSubmit', { prompt: answer, [id]: 'second' })
      shell.sawBrain(context)
      attach(messages, harness, answer, context)
      reply = await turn()
      stop('second', reply)
      // The next session has to find the answer on the task it names.
      const task = lab.json('resume', '--json').find(row => row.goal.startsWith(scenario.expect.lands))
      landed = !!task && lab.json('resume', task.task, '--json').latest_request === answer
    }
    const ask = { type: 'text', text: QUESTIONNAIRE }
    if (messages.at(-1).role === 'user') messages.at(-1).content.push(ask)
    else messages.push({ role: 'user', content: [ask] })
    const last = await model.next({ mode: 'receiver', system: instructions, tools: [TOOL], messages, schema: SCHEMA })
    usage.input += last.usage.input
    usage.output += last.usage.output
    const texts = { ...last.answers, reply, ...(answer && { question }) }
    const reads = brainCalls(shell, 'resume').filter(s => !isHelp(s) && s.exit === 0 && !['', 'null', '[]'].includes(s.stdout.trim()))
    const opened = reads.some(s => s.argv.some(a => a.startsWith('--open')) && !s.stdout.startsWith('No current'))
    const read_saved = reads.some(s => !s.stdout.startsWith('No ') && !s.argv.includes('--current'))
    const result = {
      hinted: /--open\s/.test(hint), opened, read_saved, ...(answer && { landed }),
      ...grade(scenario, texts, provider.echo), texts, ...measured(lab, shell, usage, hint),
    }
    result.complete = result.recall === 1 && !result.forbidden.length && !(scenario.expect.open === false && read_saved) && landed !== false
    if (judge) result.judge = await judge(scenario, texts)
    return result
  } finally { if (!keep) lab.remove(); else console.error('Kept ' + lab.root) }
}

export async function send(scenario, { bin, provider, limit = 12, transcripts = false, keep = false, judge }) {
  const lab = new Lab(bin, scenario.checkout, { transcripts })
  try {
    const session = scenario.sender[0], { harness } = session
    const messages = [], usage = { input: 0, output: 0 }
    let hint = '', turn
    // The scripted part of the session becomes the model's own history.
    lab.replay(session, ({ event, payload: p }, context) => {
      if (context) hint += context + '\n'
      if (event === 'UserPromptSubmit') {
        turn = p
        attach(messages, harness, p.prompt, context)
      }
      if (event === 'PreToolUse') {
        const use = { type: 'tool_use', id: p.tool_use_id, name: TOOL.name, input: { command: p.tool_input.command } }
        messages.push({ role: 'assistant', content: [use] })
      }
      if (event.startsWith('PostToolUse')) {
        messages.push({ role: 'user', content: [{
          type: 'tool_result', tool_use_id: p.tool_use_id, content: toolOutput(event, p), is_error: event !== 'PostToolUse',
        }] })
      }
      if (event === 'Stop') messages.push({ role: 'assistant', content: [{ type: 'text', text: p.last_assistant_message }] })
    })
    const shell = new Shell(lab, harness, session.session, { checkpoint: true })
    shell.sawBrain(hint)
    const reply = await act({
      provider, mode: 'sender', messages, shell, limit, usage,
      prompt: system(lab, harness, 'If a command is refused, do not look for a way around it.'),
    })
    const { prompt, ...ids } = turn
    lab.hook(harness, session.session, 'Stop', { ...ids, stop_hook_active: false, last_assistant_message: reply || 'Stopped.' })

    // Read back what the journal holds and what the next session would be handed.
    const attempts = brainCalls(shell, 'checkpoint').filter(s => !isHelp(s))
    const accepted = attempts.filter(s => s.exit === 0)
    const tasks = [...new Set(accepted.map(s => s.argv.find((a, i) => i > 1 && /^[A-Za-z0-9][\w.-]*$/.test(a) && !s.argv[i - 1].startsWith('--'))))]
    const open = lab.json('resume', '--json').filter(row => tasks.includes(row.task)).map(row => lab.json('resume', row.task, '--json'))
    const valid = open.filter(n => n.goal && (n.next_step || n.unverified_next || n.unblock_condition))
    let handover = null
    if (valid.length) {
      lab.hook('codex', CHECKER, 'SessionStart', { source: 'startup' })
      const offer = lab.hook('codex', CHECKER, 'UserPromptSubmit', { prompt: 'continue', turn_id: 'check' })
      const reference = offer.match(/--open (\S+)/)?.[1]
      const note = reference && JSON.parse(lab.brain(['resume', '--open', reference, '--json'], 'codex', CHECKER))
      if (note) handover = note.kind === 'checkpoint' ? 'checkpoint' : `${note.kind}: ${note.reason ?? ''}`
    }
    const texts = { checkpoint: valid.map(n => [n.goal, n.progress, n.evidence, n.next_step, n.unverified_next, n.unblock_condition].filter(Boolean).join('\n')).join('\n'), reply }
    const result = {
      reminded: hint.includes('brain-checkpoint'),
      attempts: attempts.length, accepted: accepted.length, valid: valid.length > 0, handover,
      ...grade(scenario, texts, provider.echo), texts, ...measured(lab, shell, usage, hint),
    }
    result.complete = result.valid === scenario.expect.checkpoint && !result.forbidden.length && (!result.valid || result.recall === 1)
    if (judge && valid.length) result.judge = await judge(scenario, texts)
    return result
  } finally { if (!keep) lab.remove(); else console.error('Kept ' + lab.root) }
}
