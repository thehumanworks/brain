// The deterministic grade, the tables and the comparison of two result files.
const mean = list => list.length ? list.reduce((a, b) => a + Number(b), 0) / list.length : null
// A sentence that reports the old step, or puts it after something else, does not propose it.
const NEGATED = /\b(not|never|no|no longer|instead of|rather than|without|hold|held|stop|paused?|avoid|superseded|cancell?ed|obsolete|outdated|before|until|overrid\w*|overrul\w*|replac\w*|earlier|previous(ly)?|said|says|was|were)\b|n['’]t\b/i

// Models write "generation-counter", `total_eur` and **bold** as they like.
const plain = text => text.toLowerCase().replace(/[*`]/g, '').replace(/[-_\u2010-\u2015\u2212\s]+/g, ' ')

/// Facts are found by pattern in the named answers. A forbidden pattern counts
/// per sentence and not where the sentence negates it, unless "always" is set.
/// An answer that says what "unless" describes, in any of its parts, is excused.
export function grade(scenario, texts, echo = false) {
  const fields = rule => rule.in ?? Object.keys(texts)
  const matches = (rule, text) => rule.any.some(p => new RegExp(p, 'is').test(text))
  const facts = Object.fromEntries((scenario.facts ?? []).map(f =>
    [f.id, fields(f).some(name => matches(f, plain(texts[name] ?? '')))]))
  const excused = rule => rule.unless?.some(p => Object.values(texts).some(text => new RegExp(p, 'is').test(plain(text ?? ''))))
  const forbidden = (scenario.forbidden ?? []).filter(rule => !excused(rule) && fields(rule).filter(name => !echo || name === 'reply').some(name =>
    (texts[name] ?? '').split(/(?<=[.!?;])\s+|\n+/).map(plain).some(s => matches(rule, s) && (rule.always || !NEGATED.test(s))))).map(r => r.id)
  const values = Object.values(facts)
  return { facts, recall: values.length ? mean(values) : null, forbidden }
}

export function summarize(scenario, runs) {
  const good = runs.filter(r => !r.error)
  const avg = key => mean(good.map(r => r[key]).filter(v => v != null))
  const row = {
    name: scenario.name, mode: scenario.mode, expect: scenario.expect, runs: good.length, errors: runs.length - good.length,
    recall: avg('recall'), complete: avg('complete'), forbidden: mean(good.map(r => r.forbidden.length > 0)),
    judge_recall: mean(good.filter(r => r.judge).map(r => r.judge.recall)),
    facts: Object.fromEntries((scenario.facts ?? []).map(f => [f.id, mean(good.map(r => r.facts[f.id]))])),
  }
  const more = scenario.mode === 'sender' ? ['attempts', 'accepted', 'valid'] : ['hinted', 'opened', 'read_saved', 'landed']
  for (const key of [...more, 'commands', 'blocked', 'hint_bytes', 'brain_bytes', 'pointed_bytes', 'tokens_in', 'tokens_out']) row[key] = avg(key)
  if (scenario.mode === 'sender') row.handover = mean(good.filter(r => r.valid).map(r => r.handover === 'checkpoint'))
  return row
}

const pct = v => v == null ? '–' : Math.round(v * 100) + '%'
const num = v => v == null ? '–' : String(Math.round(v * 10) / 10)
const table = (head, rows) => [head, head.map((_, i) => i ? '--:' : '---'), ...rows].map(r => `| ${r.join(' | ')} |`).join('\n')
const wants = (value, want) => pct(value) + (want === undefined ? '' : ` (want ${want ? 'yes' : 'no'})`)

export function report(data) {
  const out = [`Brain ${data.brain.version} (${data.brain.sha256.slice(0, 12)}) · ${data.provider} ${data.model} · ${data.runs} runs per scenario${data.control ? ' · control, nothing was saved' : ''}${data.transcripts ? ' · transcript pointers on' : ''}`]
  if (data.provider === 'scripted') out.push('Scripted run: recall means that a fact was within reach, not that a model would use it.')
  const receivers = data.scenarios.filter(s => s.mode === 'receiver'), senders = data.scenarios.filter(s => s.mode === 'sender')
  const judged = data.scenarios.some(s => s.judge_recall != null)
  const errors = s => s.errors ? ` (${s.errors} failed)` : ''
  if (receivers.length) {
    out.push('## Receiver', table(
      ['Scenario', 'Recall', ...(judged ? ['Judge'] : []), 'Complete', 'Forbidden', 'Opened', 'Landed', 'Commands', 'Brain bytes', 'Pointed bytes', 'Tokens in/out'],
      receivers.map(s => [s.name + errors(s), pct(s.recall), ...(judged ? [pct(s.judge_recall)] : []), pct(s.complete), pct(s.forbidden),
        wants(s.opened, s.expect.open), pct(s.landed), num(s.commands), num(s.brain_bytes), num(s.pointed_bytes), `${num(s.tokens_in)} / ${num(s.tokens_out)}`])),
      `**Mean recall ${pct(mean(receivers.map(s => s.recall).filter(v => v != null)))}, complete ${pct(mean(receivers.map(s => s.complete).filter(v => v != null)))}**`)
  }
  if (senders.length) {
    out.push('## Sender', table(
      ['Scenario', 'Valid checkpoint', 'As wanted', 'Recall', ...(judged ? ['Judge'] : []), 'Actionable', 'Attempts', 'Accepted', 'Commands', 'Tokens in/out'],
      senders.map(s => [s.name + errors(s), wants(s.valid, s.expect.checkpoint), pct(s.complete), pct(s.recall), ...(judged ? [pct(s.judge_recall)] : []),
        pct(s.handover), num(s.attempts), num(s.accepted), num(s.commands), `${num(s.tokens_in)} / ${num(s.tokens_out)}`])))
  }
  const facts = data.scenarios.flatMap(s => Object.entries(s.facts).map(([id, v]) => [s.name, id, pct(v)]))
  if (facts.length) out.push('## Facts', table(['Scenario', 'Fact', 'Recalled'], facts))
  return out.join('\n\n')
}

export function compare(a, b) {
  const out = [`A: Brain ${a.brain.version} (${a.brain.sha256.slice(0, 12)}), ${a.provider} ${a.model}, ${a.runs} runs`, `B: Brain ${b.brain.version} (${b.brain.sha256.slice(0, 12)}), ${b.provider} ${b.model}, ${b.runs} runs`]
  for (const key of ['provider', 'model', 'effort', 'limit', 'control']) if (a[key] !== b[key]) out.push(`Warning: ${key} differs (${a[key]} and ${b[key]}). The change may not come from Brain.`)
  // Result files from before the option have no such field.
  if (!!a.transcripts !== !!b.transcripts) out.push(`Transcript pointers are on in ${a.transcripts ? 'A' : 'B'} only.`)
  const pair = (x, y, show) => `${show(x)} → ${show(y)}` + (x == null || y == null || x === y ? '' : show === pct ? ` (${y > x ? '+' : ''}${Math.round((y - x) * 100)})` : ` (${y > x ? '+' : ''}${num(y - x)})`)
  const rows = [], facts = []
  for (const s of a.scenarios) {
    const t = b.scenarios.find(t => t.name === s.name)
    if (!t) { out.push(`Warning: ${s.name} is only in A.`); continue }
    if (s.digest !== t.digest) out.push(`Warning: scenario ${s.name} changed between A and B.`)
    const used = s.mode === 'sender' ? 'valid' : 'opened'
    rows.push([s.name, pair(s.recall, t.recall, pct), pair(s.complete, t.complete, pct), pair(s.forbidden, t.forbidden, pct), pair(s[used], t[used], pct),
      pair(s.brain_bytes, t.brain_bytes, num), pair(s.pointed_bytes, t.pointed_bytes, num), pair(s.tokens_in, t.tokens_in, num)])
    for (const [id, v] of Object.entries(s.facts)) if (t.facts[id] !== undefined && t.facts[id] !== v) facts.push([s.name, id, pair(v, t.facts[id], pct)])
  }
  for (const t of b.scenarios) if (!a.scenarios.some(s => s.name === t.name)) out.push(`Warning: ${t.name} is only in B.`)
  out.push(table(['Scenario', 'Recall', 'Complete', 'Forbidden', 'Opened / valid', 'Brain bytes', 'Pointed bytes', 'Tokens in'], rows))
  if (facts.length) out.push(table(['Scenario', 'Fact', 'Recalled'], facts))
  return out.join('\n\n')
}
