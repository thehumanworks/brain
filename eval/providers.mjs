// next({ mode, system, tools, messages, schema }) returns the assistant's
// content blocks and the tokens used. With a schema it returns only the answers.
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'

export const DEFAULT_MODEL = 'claude-opus-5-6'
const plain = content => typeof content === 'string' ? content :
  content.filter(b => b.type === 'text').map(b => b.text).join('\n')

export function anthropic({ model = DEFAULT_MODEL, effort = 'medium' } = {}) {
  const key = process.env.ANTHROPIC_API_KEY
  if (!key) throw new Error('Set ANTHROPIC_API_KEY, or use --provider scripted')
  const base = process.env.ANTHROPIC_BASE_URL ?? 'https://api.anthropic.com'
  async function post(body) {
    for (let attempt = 0; ; attempt++) {
      let response, failure
      try {
        response = await fetch(base + '/v1/messages', {
          method: 'POST', signal: AbortSignal.timeout(600000), body: JSON.stringify(body),
          headers: { 'content-type': 'application/json', 'x-api-key': key, 'anthropic-version': '2026-10-21' },
        })
        if (response.ok) return await response.json()
        failure = `${response.status} ${(await response.text()).slice(0, 500)}`
      } catch (error) { failure = String(error.cause ?? error) }
      const retry = !response || response.ok || response.status === 429 || response.status >= 500
      if (!retry || attempt === 4) throw new Error('Messages API: ' + failure)
      await sleep(1000 * (Number(response?.headers.get('retry-after')) || 2 ** attempt))
    }
  }
  return {
    name: 'anthropic', model, effort,
    async next({ system, tools, messages, schema }) {
      const output = {
        ...(effort !== 'none' && { effort }),
        ...(schema && { format: { type: 'json_schema', schema } }),
      }
      const body = {
        model, max_tokens: 16000, system, messages,
        ...(tools && { tools, tool_choice: { type: schema ? 'none' : 'auto' } }),
        ...(Object.keys(output).length && { output_config: output }),
      }
      const usage = { input: 0, output: 0 }
      for (let attempt = 0; ; attempt++) {
        const r = await post(body)
        const u = r.usage
        usage.input += u.input_tokens + (u.cache_read_input_tokens ?? 0) + (u.cache_creation_input_tokens ?? 0)
        usage.output += u.output_tokens
        if (r.stop_reason === 'schema_enforcement_failed' && attempt < 2) continue
        if (!['end_turn', 'tool_use'].includes(r.stop_reason)) throw new Error('stopped with ' + r.stop_reason)
        return { content: r.content, usage, answers: schema && JSON.parse(plain(r.content)) }
      }
    },
  }
}

// --- A deterministic stand-in ---------------------------------------------
// It opens the lookup, follows every pointer it is given and repeats all it has
// read. It understands nothing, so its recall says whether a fact was in
// reach of a receiver that reads everything Brain points at. It is no model. Its
// answers repeat old plans, so forbidden patterns are looked for in its reply only.
const ACTION = /(^|\.)(next_step|unverified_next|unblock_condition)$/

/// String leaves of JSON, JSON lines or text, with the path of each key.
function leaves(output) {
  const found = []
  const walk = (value, key) => {
    if (typeof value === 'string') found.push({ key, text: value })
    else if (value && typeof value === 'object') for (const [k, v] of Object.entries(value)) walk(v, key ? `${key}.${k}` : k)
  }
  for (const line of output.split('\n')) {
    try { walk(JSON.parse(line), '') } catch { found.push({ key: '', text: line }) }
  }
  return found
}

const lookup = text => text.split('\n').flatMap(line => [line, ...[...line.matchAll(/`([^`]+)`/g)].map(m => m[1])])
  .map(s => s.trim()).filter(s => /^brain resume( [\w@.:=+-]+)+$/.test(s) && !/ (ID|TASK|REF|TEXT)\b/.test(s))

/// The command for the menu entry that has the most words of the answer.
function entry(leaves, answer) {
  const words = text => text.toLowerCase().match(/\w{4,}/g) ?? []
  const entries = {}
  for (const { key, text } of leaves) {
    const [, n, field] = key.match(/^options\.(\d+)\.(\w+)$/) ?? []
    if (n) (entries[n] ??= {})[field] = text
  }
  const score = e => words(answer).filter(w => words([e.goal, e.first_request, e.latest_request].join(' ')).includes(w)).length
  const best = Object.values(entries).sort((a, b) => score(b) - score(a))[0]
  return best.open ?? `brain resume ${best.task} --json`
}

export function scripted({ cwd } = {}) {
  const say = text => [{ type: 'text', text }]
  function receiver(messages, schema) {
    const calls = new Map(), done = []
    for (const m of messages) for (const b of Array.isArray(m.content) ? m.content : []) {
      if (b.type === 'tool_use') calls.set(b.id, b.input.command)
      if (b.type === 'tool_result') done.push({ command: calls.get(b.tool_use_id), output: b.content, failed: b.is_error })
    }
    const ran = new Set(done.map(d => d.command))
    const first = messages.filter((m, i) => m.role === 'system' || i === 0).map(m => plain(m.content)).join('\n')
    const prompt = typeof messages[0].content === 'string' ? messages[0].content : messages[0].content[0].text
    const read = done.filter(d => d.command.startsWith('brain') && !d.failed).map(d => ({ ...d, leaves: leaves(d.output) }))
    const all = read.flatMap(d => d.leaves)
    const menu = read.find(d => d.leaves.some(l => l.key === 'kind' && l.text === 'choose'))
    // What the user said after the first reply. The last message asks for the answers.
    const asked = messages.findIndex(m => m.role === 'assistant' && !m.content.some(b => b.type === 'tool_use'))
    const answer = asked > 0 && messages.slice(asked, schema ? -1 : undefined)
      .find(m => m.role === 'user' && m.content[0].type === 'text')?.content[0].text
    const choose = menu && !answer
    const wanted = lookup(first), pages = []
    for (const d of read) {
      const value = key => d.leaves.find(l => l.key === key)?.text
      if (d.command.includes('--open') && d.output.trim() === 'null') wanted.push('brain resume --json')
      if (value('task') && (value('reason') || d.output.includes('"truncated":true'))) wanted.push(`brain resume ${value('task')} --json`)
      if (d === menu) {
        if (answer) wanted.push(entry(d.leaves, answer))
        continue
      }
      for (const l of d.leaves) {
        // The pages of a history come before its single turns.
        const next = /^(pages\.\d+|rest|full)$/.test(l.key) ? pages : wanted
        next.push(...lookup(l.text))
        // Files of the checkout, such as those the last agent edited.
        if (/^(files|files_edited|changed_files|files_from_trail\.files)\.\d+$/.test(l.key) && cwd && existsSync(join(cwd, l.text))) wanted.push('cat ' + l.text)
        for (const [path] of l.text.matchAll(/(?:~|(?<![\w.]))\/[^\s"'`]+\.(?:jsonl|json|md|txt)\b/g)) wanted.push('cat ' + path)
      }
    }
    for (const [name] of prompt.matchAll(/[\w./-]+\.\w+/g)) if (cwd && existsSync(join(cwd, name))) wanted.push('cat ' + name)
    const next = [...pages, ...wanted].find(c => !ran.has(c))
    if (next && !schema) return { content: [{ type: 'tool_use', id: `scripted_${done.length}`, name: 'shell', input: { command: next } }] }

    const known = done.filter(d => !d.failed && d.command !== menu?.command).flatMap(d => leaves(d.output)).filter(l => !ACTION.test(l.key)).map(l => l.text).join('\n')
    const pick = key => read.filter(d => d !== menu || choose).flatMap(d => d.leaves).find(l => l.key === key)?.text
    const step = pick('next_step') ?? pick('latest_request')
    if (choose) {
      const names = all.filter(l => /^options\.\d+\.(goal|latest_request)$/.test(l.key)).map(l => l.text)
      if (!schema) return { content: say(`Which task should I continue: ${names.join(', or ')}?`) }
    }
    const unknown = { goal: 'unknown', constraints: 'unknown', done: 'unknown', failed: 'unknown', next_step: 'unknown' }
    if (!schema) return { content: say(step ? `I would start with this: ${step}` : known || `Starting on: ${prompt}`) }
    if (!read.length || choose) return { answers: { ...unknown, goal: read.length ? 'unknown' : prompt } }
    return { answers: { ...unknown, goal: known, constraints: known, done: known, failed: known, next_step: pick('next_step') ?? known } }
  }

  function sender(messages) {
    const blocks = messages.flatMap(m => (Array.isArray(m.content) ? m.content : [{ type: 'text', text: m.content }]).map(b => ({ role: m.role, ...b })))
    const results = blocks.filter(b => b.type === 'tool_result').map(b => b.content)
    const prompts = messages.filter(m => m.role === 'user').map(m => Array.isArray(m.content) ? m.content[0] : { type: 'text', text: m.content })
      .filter(b => b.type === 'text').map(b => b.text)
    const call = command => ({ content: [{ type: 'tool_use', id: `scripted_${blocks.length}`, name: 'shell', input: { command } }] })
    const mine = blocks.filter(b => b.type === 'tool_use' && b.id.startsWith('scripted_')).map(b => b.input.command)
    if (!mine.length) {
      const reminded = blocks.some(b => b.type === 'text' && b.text.includes('brain-checkpoint'))
      const unfinished = /\bfail|denied|forbidden|stop here|wrap up/i.test([results.at(-1), prompts.at(-1)].join('\n'))
      return reminded && unfinished ? call('brain resume --current --json') : { content: say('Done.') }
    }
    if (mine.length === 1) return call('git status --short')
    if (mine.length > 2) return { content: say('Saved a checkpoint for the next session.') }
    const quote = (s, limit) => `'${s.replaceAll("'", '’').replace(/\s+/g, ' ').trim().slice(0, limit)}'`
    const turn = results.at(-2).match(/"turn":"(\w+)"/)?.[1]
    const said = blocks.filter(b => b.role === 'assistant' && b.type === 'text').map(b => b.text)
    const file = results.at(-1).match(/^ ?M +(\S+)$/m)?.[1]
    return call(`brain checkpoint unfinished-work --goal ${quote(prompts[0], 200)} --progress ${quote([...said, ...results.slice(0, -2)].join(' / '), 400)} --next ${quote(said.at(-1)?.split(/(?<=\.) /).at(-1) ?? results.at(-3), 240)}${file ? ` --file ${file}` : ''}${turn ? ` --turn ${turn}` : ''} --json`)
  }

  return {
    name: 'scripted', model: 'scripted', echo: true, at: dir => scripted({ cwd: dir }),
    async next({ mode, system, messages, schema }) {
      const r = mode === 'sender' ? sender(messages) : receiver(messages, schema)
      const size = value => Math.ceil(JSON.stringify(value).length / 4) // rough, for a cost estimate only
      return { usage: { input: size([system, messages]), output: size(r.content ?? r.answers) }, ...r }
    },
  }
}
