// Writes the long scenarios. A story in stories/ has the turns that matter and
// what the rest of the work is about. This fills in ordinary turns around them.
//   node eval/long.mjs            write scenarios/<story>.json
// The same story always gives the same bytes. The self-test checks that.
//
// A story has, next to the fields of a scenario:
//   seed, turns      where the pseudo-random choices start, and how many turns
//   planted          the turns written by hand, by number: `ask`, `say`, and maybe `tools` or a `brain` command
//   parts            pieces of the work. Each gives three turns: a question (`ask`, `why`), the change (`fix`,
//                    `code`, a `test` with its `check`) and a follow-up (`edge`, `edgeSay`)
//   tools, probes    tool calls per ordinary turn, and longer commands with their output to pick from
//   replyLength      the shortest replies to aim for, from and to
import { readdirSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = import.meta.dirname

// [a|b] is a choice, {name} a value. None of these may touch a planted fact.
const GO = [
  '[Sounds good|That makes sense|Agreed|Fine with me], [change it like that|do it that way|go ahead with that]. [Add a test for it as well|Please cover it with a test], {part} has caused trouble before.',
  '[OK|Right], then let us [do that|change that] for {part}. [Keep the change small|Not more than necessary], I want to be able to read the diff [on the train|over lunch].',
  'I [thought|guessed] it would be something like that. [Please fix it|Go and fix it], and [tell me|write down] what you [tried|measured] so I can explain it to the others.',
  '[Yes please|Yes], [take that route|do it like you describe]. If you [notice|come across] something else around {part}, tell me first and leave it as it is.',
  'That is [clearer|easier to follow] than I expected. Make the change in {file} and run the tests [afterwards|when you are done], I will look at it [this afternoon|in between two calls].',
  '[Good explanation|Thanks, that helps]. I am [convinced|fine with it], so please [put it in|build it]. What I care about is that {part} [does not surprise us|behaves] [on a bad day|when nobody is watching].',
  'Let us do it. [How large will the change be|Is that a big change]? If it is only {file}, you can [start right away|just do it], otherwise [say so|give me a short list] first.',
  '[Then|In that case] please change it. I [would like|want] a test that fails without the change, [we have been fooled by green tests before|otherwise I never know whether it tests anything].',
  'Good [find|catch]. [Go on and repair it|Repair it please]. And have a look [whether|if] the comment at the top of {file} is still right afterwards, [half of them are out of date|I would not trust it].',
  '[All right|Okay], I follow you. Do it for {part}, [show me the numbers before and after|with a number before and after], and then we [take the next thing|move on].',
  'I asked a colleague and [she agrees|he sees it the same way]. So please go ahead with {part}. [Nothing fancy|The plain version is enough], we can still improve it later.',
  '[Do that|Yes, do that]. I had [something more complicated|a bigger rewrite] in mind for {part}, but [yours is better|this is easier to look after].',
  'That explains [a lot|the complaints from last week]. [Please change it now|Please do it now], and use a name for it that [somebody new understands|I will still understand in a year].',
  '[Perfect|Great], do it. The only thing I ask is that {fn} or whatever you call it stays [short|readable], [the file is long enough already|I have to maintain it later].',
]
const TAIL = [
  '[No hurry with this|It is not urgent], but I want it [off my list|out of the way].', 'If the answer is no, [a short no is fine|just say so].', '[I may be wrong about that|Correct me if I am wrong].',
  'I [only saw it in passing|have not looked at the code myself].', '[Somebody asked me that yesterday|The question came up in the meeting this morning].', 'A [rough|quick] answer is enough [for now|at first].',
  'You can use the data from [last week|yesterday] to try it.', '[I would like to understand it|I want to know how it works] before we decide.', 'If you need [an example|a real case], I can look for one.',
  '[Sorry for jumping around|This is a bit off the path], it just came to my mind.', 'I [wrote it down|made a note of it] a while ago and forgot about it.', 'It [bothers|has bothered] me every time I see it.',
]
const LOOK = [
  'I [read|went through] {file} from top to bottom and [followed the calls|looked at who calls it], and {part} is [only used in one place|used from two places].', '[There is no test|I found no test] for {part} so far, [which explains why nobody noticed|so this went unnoticed].',
  'To be sure I [added a few prints|put in some temporary output] and [ran it with real data|repeated it with a copy of the real data]. [That is gone again|I took it out again].', 'I also [looked into|checked] {other}, because [it does something similar|the two depend on each other]. [It is not affected|Nothing is wrong there].',
  'The history of the file [does not help much|says little], the [last change|last commit] there is [two|three] years old and only [renamed something|fixed a typing error].', 'I could [reproduce it|see it] [in the first attempt|every time], with {n} [different inputs|examples from the last weeks].',
  '[This is from reading and measuring|I have measured this], [not from a guess|so it is more than a guess], but only [on this machine|with the data that I have here].', 'The [comment|description] above it [describes an older version|does not match the code any more], so [do not rely on it|I would not go by that].',
  'It took me a while because the [name|naming] suggests something else. {fn} [would be a better name|is what I would call it].', '[I have not changed anything yet|Nothing is changed so far], [I wanted to ask first|this is only what I found].',
  'I [compared|checked] {n} cases [by hand|one after another], and [all of them fit this explanation|they all point in the same direction].', 'What [surprised me|I did not expect] is that it [never led to an error message|left no trace in the log].',
  'It has been like that [since the first version|for as long as the history goes back], so it is [not a recent mistake|nothing that we broke].',
  'I [wrote down|noted] three examples [for the test|that can go into the test later], [a normal one and two odd ones|the two worst ones and an ordinary one].', '[Anything else|Everything else] in {file} [looks fine|is in order], I [read it along the way|had to read it anyway].',
  '[One guess of mine was wrong|My first idea was wrong], I [suspected|had blamed] {other} and [lost ten minutes there|that turned out to be innocent].', 'It is [easy to miss|hard to see], because the [usual case|normal case] works and only [about one in {n}|every now and then one] goes wrong.',
  '[Two of the examples|Some of the examples] I [looked at|tried] came from [the last version|before the last change], and they [behave the same|show the same thing].', 'If you want to [see it yourself|try it], [start with|look at] {file} and [search for|look for] the part about it, [it is short|it fits on one screen].',
]
const OFFER = [
  'The change would [stay within|be limited to] {file} and be [about {lines} lines|rather small], plus a test.', 'If you agree I [would|will] change it in {file} and [add a test|cover it with a test].', '[Shall I go ahead|Do you want me to change it]? I [expect|see] no effect on the rest.',
  'I would do it [in one step|as a single change], so that it can be [taken back|undone] easily.', 'I [suggest|propose] a small function, {fn}, so that it can be tested [by itself|without everything around it].', '[It is your call|You decide], but [I would do it now|I would not leave it like that].',
  'It is [half an hour of work|not much work], [most of it for the test|and most of that is the test].', '[Tell me|Let me know] if you [see it differently|want it another way], otherwise I start with the test.',
]
const RESULT = [
  '[The tests pass|All tests pass], {passed} [of them|in total] now, in {secs} seconds.', 'I ran [the complete suite|everything] [once more|afterwards], {passed} tests in {secs} seconds and [no failures|nothing red].', 'The suite is at {passed} tests and [green|passes], it takes {secs} seconds.',
  '"{test}" is [new|the new test], and with it all {passed} [tests pass|are green].', '{passed} tests pass, [including the new one|with the new one among them], after {secs} seconds.', '[The run is clean|It is all green], {passed} tests, {secs} seconds.',
]
const NOTE = [
  'The new test [fails without the change|was red before the change], I [checked that|made sure of it] by [taking it out again|undoing it] for a moment.', 'The [diff|change] is {lines} lines [long|in total], [nearly half of them in the test|and a third of that is the test].', '{other} [did not have to change|is untouched].',
  'I [kept|left] the [old name|existing name] where it is [called|used] from outside, so [nobody has to adapt anything|no other code has to follow].', 'The comment above {part} [says now|explains now] [why it is done this way|what the reason is], [not only what it does|since that was the part one could not see].',
  'I [first had|began with] a [longer|more general] version and [threw it away|cut it down], because [only one case is real|we need just the one case].', '[While I was there|In passing] I saw a [spelling mistake|misleading name] in {other} and [left it alone|did not touch it], [as you asked|it does not belong to this].',
  'I tried it with [an empty input|no data at all] and with [a very large one|far more than usual] as well, and [both are fine|neither caused trouble].', 'With [the data from yesterday|a copy of the real data] the result is [the same as before in every other case|identical apart from what we wanted to change].',
  'It is [no slower than before|just as fast as before], I [timed {n} runs|measured it {n} times] and the [difference is within the noise|numbers are the same].', '[There is one place left|One spot remains] where [the same thing is done by hand|the code repeats this], in {other}, and I [would leave that for later|can take care of that another time].',
  'If it [ever goes wrong|fails] in the future, the message [names|contains] [the input that caused it|what it was working on], so that you [do not have to search|can find it quickly].', 'You can see [the whole change|all of it] with git diff on {file}, it [reads from top to bottom|is in one block].',
  '[I had a look at|I went over] the [other callers|places that use it] and [they do not need anything|found no surprises].', 'I [ran it|repeated it] {n} times in a row [to rule out luck|to be sure that it is not a coincidence], with the same result [each time|every time].',
  '[Nothing of this|None of this] [is visible from outside|can be seen by the users], [apart from the result|except that it is right now].', 'The [edge cases|odd cases] are in the test as [separate lines|small examples], which makes it [easy to add another one|simple to extend].',
  'I [thought about|considered] making it [configurable|an option] and [decided against it|did not], [nobody has asked for it|it would only be one more thing to set wrongly].', '[Reading it again|On a second look], I [shortened|simplified] {fn} [a little|by a few lines], and the tests [still pass|did not mind].',
  'The first attempt [had a slip in it|was wrong in one detail], which the test [caught at once|found], so [that was worth it|it has earned its place already].', 'I [wrote|noted] the numbers [next to the test|in the comment], so that [the next person|whoever comes later] can compare.',
  '[Two lines|A few lines] in {file} were [no longer needed|dead] after that and [are gone|I removed them].', 'The [order of the steps|sequence] in {file} is [unchanged|the same as before], only [what happens inside|this one step] is different.',
  'I [showed|printed] the [old and the new result|results before and after] side by side for {n} cases, and [the differences are the ones we wanted|only the wrong ones changed].', '[I also looked for|I searched for] the same [mistake|pattern] in {other} and [did not find it|it is not there].',
  '[Memory|The memory use] is [the same|unchanged], I [looked at that too|checked it as well], because it was [a question last time|easy to get wrong here].', '[The name|The function name] {fn} is [new|my choice], [change it if you like|I am open to a better one].',
  '[Somebody who reads|Whoever reads] {file} for the first time [should understand|can follow] {part} now [without asking|without knowing the story].', 'I [left a note|wrote one sentence] in the test about [where the example comes from|why this example matters], [it was a real case|it is taken from the log].',
  '[That covers|This covers] the {n} [cases|examples] that I [had collected|found before], [and a few made up ones|plus one that I made up].',
]
const CLOSE = [
  '[That is all for this one|This part is done], [we can go on|I am ready for the next thing].', '[Have a look when you have time|You can look at it whenever it suits you], it is not committed yet.', '[Tell me|Say so] if you want [a different name|other wording] for it.',
  'From my side {part} is [finished|done].', '[I would leave it at that|I would stop here with this one].', 'If [something looks odd|you see something strange] [there|with it] in the next days, {file} is the place to look.', '[What is next|What comes next]?', 'I [will keep an eye on it|will watch it] during the next runs.',
]
const STUMBLE = ['The first run failed, because I had [mixed up two names|left out a bracket] in {file}. That is corrected.', 'One test was red at first, [the mistake was mine|I had a typing error in the test], and it is fixed.']
// Ordinary turns that belong to no part.
const BETWEEN = [
  ['Can you give me a short overview of what we have changed so far? I [lost track|have to report on it tomorrow] and [the diff is long by now|I do not want to read the whole diff].',
    'So far the changes are in {file} and {other}, with tests for each of them. Every step has its own small function, so the diff looks longer than it is. Roughly a third of the new lines are tests. The behaviour changed only where we talked about it, and the rest was left alone on purpose. If you have to report on it, I would describe the problems and what the users notice, and not the functions.'],
  ['Please read through everything we have done [with fresh eyes|as if somebody else had written it]. Is there anything you would [complain about in a review|not let pass]?',
    'I read the whole diff once more. Two things would come up in a review. {file} had a function that does two jobs, and I split it, and a test in the middle of the file depended on the one before it, which I also changed. Everything else is a matter of taste. The names are consistent, there is no leftover output, and no function is longer than one screen. I would let it pass now.'],
  ['How long does the test suite take by now, and is there one that is [particularly slow|much slower than the others]? [I have the feeling that it gets longer every day|Yesterday I waited for it and got bored].',
    'It takes {secs} seconds for {passed} tests. One test took more than half of that, since it really waited for a time limit to pass. I pass the clock in now, so nothing has to wait. The others are all below a tenth of a second. The order does not matter either, I ran them in random order five times. If it ever gets above ten seconds again, I would look for another real wait first.'],
  ['I [tried to run it|ran it] on my own machine and [got a warning|there was a warning] that I do not see with you. It [still works|seems to work], but I do not like warnings that I do not understand.',
    'That comes from a newer version of the tools on your machine. It warns about a spelling that will go away in one of the next releases, in {other}. I changed the two lines to the new spelling, which the older version understands as well. The warning is gone here with both versions. Nothing about the behaviour is different, and the tests give the same result on both.'],
  ['Could you tidy up the test file a little? It [grew|has grown] with every change, and I [could not find|had trouble finding] the one from this morning.',
    'I sorted the tests by the file they belong to and gave them names that say what is expected, not what is called. Two of them checked the same thing with other numbers, so I made one out of them. The examples that were repeated are at the top now. There are {passed} tests, and they all pass. I changed no expectation while moving them, and the diff of that step shows only moved lines.'],
  ['What would happen if we [stopped here and used it as it is|put this into use today]? [I am asking because|The reason I ask is that] somebody wants to know when it is ready.',
    'What we have changed so far could be used, each step stands on its own. The parts that we have not talked about yet would simply work as they did before. I would still wait until the list is done, because everybody has to be told only once then. If somebody needs a date, I would give them one after the next two points and not today. The tests cover what is there, {passed} of them.'],
  ['There is a comment in {file} that says "do not touch". Do you know why? Whoever wrote it [has left|does not remember].',
    'The comment is older than the function below it. In the history it stood above a workaround for a bug in a library, and the workaround was removed with an update two years ago. Only the comment stayed. I took it out and ran everything, and as expected there is no difference. I searched for similar ones and found one more in {other}, with the same story, so that is gone as well.'],
  ['Can we make the messages in the log [a bit more uniform|look the same everywhere]? [Every file has its own style|Some have a capital letter, some have none], and I search them a lot.',
    'They all have the same form now, first what happened, then the object, then the number. I left the level of each message as it was. There were 23 of them, five of which nobody could have understood without the code, such as "ok 2". Those say what is meant now. Nothing reads these messages automatically, I checked that before I changed them. The tests pass, and one of them compares the form of a line.'],
]

function random(seed) {
  let a = seed
  return () => {
    a = a + 0x6d2b79f5 | 0
    let t = Math.imul(a ^ a >>> 15, 1 | a)
    t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t
    return ((t ^ t >>> 14) >>> 0) / 4294967296
  }
}

const RAN = {
  python: (n, s) => `${n} passed in ${s}s`, go: (n, s) => `ok  \tcatalog-search/internal\t${s}s`,
  make: n => `${n} checks passed`, bundle: (n, s) => `Finished in ${s} seconds\n${n} examples, 0 failures`,
}

export function generate(story) {
  const { seed, turns, tools, probes = [], replyLength, run, failure, testFile, test, planted, parts, checkout, harness, session, ...rest } = story
  const next = random(seed), below = n => Math.floor(next() * n)
  // Draws every line of a list before one comes again.
  const decks = new Map()
  const draw = list => {
    if (!decks.get(list)?.length) {
      const deck = [...list]
      for (let i = deck.length - 1; i > 0; i--) { const j = below(i + 1); [deck[i], deck[j]] = [deck[j], deck[i]] }
      decks.set(list, deck)
    }
    return decks.get(list).pop()
  }
  const files = structuredClone(checkout.files), steps = [], id = harness === 'claude' ? 'prompt_id' : 'turn_id'
  let turn = 0, call = 0, passed = 9 + below(20)
  const event = (event, payload) => steps.push({ event, payload: { ...(event !== 'SessionStart' && { [id]: `p${turn}` }), ...payload } })
  const append = (file, lines) => {
    files[file] = [...files[file], ...lines]
    return { [file]: files[file] }
  }
  const tool = (tool_name, tool_input, { output = '', error, write, unfinished }) => {
    const ids = { tool_name, tool_input, tool_use_id: `${harness === 'codex' ? 'call' : 'toolu'}_${String(++call).padStart(3, '0')}` }
    event('PreToolUse', ids)
    if (write) steps.push({ write })
    if (unfinished) return
    if (error) event('PostToolUseFailure', { ...ids, error, is_interrupt: false })
    else event('PostToolUse', { ...ids, tool_response: tool_name === 'Write' ? { type: 'update', filePath: tool_input.file_path } : harness === 'codex' ? output : { stdout: output, stderr: '', interrupted: false } })
  }
  const bash = (command, result = {}) => tool('Bash', { command }, result)

  const filler = turns - Object.keys(planted).length - parts.length * 3
  if (filler < 0) throw new Error('too many parts for the number of turns')
  const queue = parts.flatMap(p => [['why', p], ['fix', p], ['edge', p]])
  // Spread the turns that belong to no part evenly, between two parts.
  for (let i = filler; i > 0; i--) queue.splice(Math.round(i * parts.length / (filler + 1)) * 3, 0, ['between', undefined])

  event('SessionStart', { source: 'startup' })
  let last = parts[0]
  while (++turn <= turns) {
    const own = planted[turn]
    if (own) {
      event('UserPromptSubmit', { prompt: own.ask })
      const calls = own.tools ?? (tools && own.say ? [{ command: own.command ?? run, output: own.output ?? RAN[run.split(' ')[0]](passed, '1.4') }] : [])
      for (const { command, output, error, append: added } of calls) {
        const write = added && Object.assign({}, ...Object.entries(added).map(([file, lines]) => append(file, lines)))
        bash(command, { output, error, write, unfinished: output === undefined && !error })
      }
      if (own.brain) steps.push({ brain: own.brain })
      if (own.say) event('Stop', { stop_hook_active: false, last_assistant_message: own.say })
      continue
    }
    const [kind, p = last] = queue.shift()
    last = p
    if (kind === 'fix') passed++
    if (kind === 'edge') passed += below(2)
    const others = [...new Set(parts.map(q => q.file))].filter(f => f !== p.file)
    const secs = (1 + below(40) / 10).toFixed(1)
    const values = { part: p.part, file: p.file, fn: p.fn + '()', test: p.test, passed, secs, get other() { return others[below(others.length)] }, get n() { return 3 + below(38) }, get lines() { return 12 + below(50) }, get count() { return 100000 + below(800000) }, get digit() { return below(10) } }
    const fill = text => text.replace(/\[([^\]]+)\]/g, (_, options) => { const all = options.split('|'); return all[below(all.length)] }).replace(/\{(\w+)\}/g, (_, name) => values[name])
      .replace(/(^|[.!?] )([a-z])(?!\w*[./(])/g, (_, before, letter) => before + letter.toUpperCase())
    const say = list => fill(draw(list))

    let ask, reply, between
    if (kind === 'between') { between = draw(BETWEEN); ask = fill(between[0]) }
    else ask = kind === 'why' ? p.ask : kind === 'fix' ? say(GO) : p.edge
    if (ask.length < 260 && kind !== 'fix' && below(2)) ask += ' ' + say(TAIL)
    event('UserPromptSubmit', { prompt: ask })

    const read = () => below(2) ? bash(`sed -n '1,120p' ${p.file}`, { output: files[p.file].join('\n') }) : bash(`git log --oneline -3 -- ${p.file}`, { output: '4c1e07a ' + checkout.commit })
    const green = () => bash(run, { output: RAN[run.split(' ')[0]](passed, secs) })
    const name = text => text.replace(/\{(file|test|n|secs|lines|count|digit)\}/g, (_, key) => values[key])
    const probe = () => { const [command, output] = draw(probes); bash(name(command), { output: name(output) }) }
    let stumbled = false
    if (kind === 'fix') {
      const added = { [p.file]: ['', ...p.code], [testFile]: test(p), ...(p.header && { 'include/node.h': [p.header] }) }
      const change = (file, lines) => {
        const write = append(file, lines)
        if (tools && harness === 'claude' && rest.mode === 'receiver') tool('Write', { file_path: `{repo}/${file}`, content: files[file].join('\n') + '\n' }, { write })
        // The sender's history has one tool, a shell.
        else if (tools) bash(`cat >> ${file} <<'EOF'\n${lines.join('\n')}\nEOF`, { write })
        else steps.push({ write })
      }
      for (const [file, lines] of Object.entries(added)) change(file, lines)
      stumbled = tools > 1 && !below(3)
      if (stumbled) {
        bash(run, { error: `Exit code 1\n${failure}: ${p.test}\n1 failed` })
        probe()
      }
      if (tools) green()
      for (let i = 2; i < tools; i++) probe()
    } else if (tools) {
      if (kind === 'why') read(); else green()
      for (let i = 1; i < tools; i++) if (i === 1) read(); else probe()
    }

    const said = kind === 'between' ? [fill(between[1])] : kind === 'why' ? [p.why, say(LOOK)] : kind === 'fix' ? [p.fix, ...(stumbled ? [say(STUMBLE)] : []), say(RESULT)] : [p.edgeSay]
    const end = kind === 'why' ? say(OFFER) : below(2) ? say(CLOSE) : ''
    const goal = replyLength[0] + below(replyLength[1] - replyLength[0])
    while ([...said, end].join(' ').length < goal) said.push(say(kind === 'why' ? LOOK : NOTE))
    reply = [...said, end].filter(Boolean).join(' ')
    event('Stop', { stop_hook_active: false, last_assistant_message: reply })
  }
  const { mode, about, ended, ...more } = rest
  return { mode, about, checkout, sender: [{ harness, session, steps }], ended, ...more }
}

/// One line per step and per rule, so that a change shows up as a small diff.
export function format(scenario) {
  const list = (items, pad) => `[\n${items.map(x => pad + '  ' + JSON.stringify(x)).join(',\n')}\n${pad}]`
  const session = ({ steps, ...s }) => `    { ${JSON.stringify(s).slice(1, -1)}, "steps": ${list(steps, '    ')} }`
  return `{\n${Object.entries(scenario).map(([key, value]) => `  ${JSON.stringify(key)}: ${key === 'sender' ? `[\n${value.map(session).join(',\n')}\n  ]`
    : ['facts', 'forbidden'].includes(key) ? list(value, '  ') : JSON.stringify(value)}`).join(',\n')}\n}\n`
}

export async function stories() {
  const names = readdirSync(join(here, 'stories')).filter(f => f.endsWith('.mjs')).sort().map(f => f.slice(0, -4))
  return Promise.all(names.map(async name => ({ name, story: (await import(`./stories/${name}.mjs`)).default })))
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  for (const { name, story } of await stories()) {
    const scenario = generate(story), text = format(scenario)
    writeFileSync(join(here, 'scenarios', name + '.json'), text)
    console.log(`${name}: ${story.turns} turns, ${Math.round(text.length / 1024)} KiB`)
  }
}
