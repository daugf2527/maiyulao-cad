import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { existsSync, lstatSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, afterEach, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { MAX_FILE_TEXT, type AiStatus, type ChatEvent } from '../../shared/chat.ts'
import type { Json } from '../cli/run.ts'

const temp = mkdtempSync(path.join(tmpdir(), 'chat-test-'))
const LOG = path.join(temp, 'log')
const standIn = (name: string) => fileURLToPath(new URL(`testing/${name}.mjs`, import.meta.url))
Object.assign(process.env, {
  STAND_IN_LOG: LOG, MAIYULAO_CLAUDE_BIN: standIn('claude'), MAIYULAO_AGY_BIN: path.join(temp, 'no-agy'), MAIYULAO_CAD_BIN: standIn('cad'), CLAUDE_CONFIG_DIR: temp, ANTHROPIC_API_KEY: 'stray',
  MAIYULAO_WEB_SETTINGS: path.join(temp, 'home', 'web.json'),
})
// Read only now, because they look at the names above when they start.
const { app } = await import('../app.ts')
const { aiStatus, closeChats, stopChats } = await import('./chats.ts')
const { cleanUp, addUpload, getDoc } = await import('../documents/store.ts')

after(async () => {
  // Programs that end or tidy up can still write into the folder for a moment, so it goes only after them.
  await closeChats()
  cleanUp()
  rmSync(temp, { recursive: true, force: true })
})

const headers = { host: 'localhost:5173', 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' }
const from = { incoming: { socket: { remoteAddress: '127.0.0.1' } } }
const request = (url: string, init: RequestInit = {}) => app.request(`http://localhost:5173/api${url}`, { headers, ...init }, from)
const openPlan = async () => (await addUpload('plan.dxf', 6, (async function* () { yield Buffer.from('0\nEOF\n') })())).id
const used = new Set<string>()
// Too many chats end the oldest ones, which must not be those of another test.
afterEach(async () => {
  await Promise.all([...used].map((chat) => request(`/chats/${chat}`, { method: 'DELETE' })))
  used.clear()
})
/** As the page does it: a question goes on after all those before it in the same chat. */
const turns = new Map<string, string[]>()
const send = (id: string, chat: string, question: string, { turn = randomUUID(), after = turns.get(chat) ?? [], ...more }: Json = {}) => {
  used.add(chat)
  turns.set(chat, [...(after as string[]), turn as string])
  return request(`/docs/${id}/ask`, { method: 'POST', body: JSON.stringify({ chat, turn, after, question, layout: 'Model', selected: [], service: 'Anthropic', ...more }) })
}
const eventsOf = (text: string) => text.trim().split('\n').map((line) => JSON.parse(line) as ChatEvent)
const ask = async (...args: Parameters<typeof send>) => eventsOf(await (await send(...args)).text())
const textOf = (events: ChatEvent[]) => events.map((event) => (event.type === 'text' ? event.text : '')).join('')
const problemOf = (events: ChatEvent[]) => {
  const last = events.at(-1)
  return last?.type === 'end' ? last.problem : assert.fail('no end')
}
const logged = () => readFileSync(LOG, 'utf8').trim().split('\n').map((line) => JSON.parse(line) as Json)
const starts = () => logged().filter((entry) => entry.args) as { args: string[]; question: string; memory: string[]; cwd: string; pid: number; env: string[]; attachments: string }[]
const results = () => logged().filter((entry) => entry.tool).map(({ result }) => result as { content: { text: string }[]; isError?: boolean })
const isRunning = (pid: number) => {
  try {
    return process.kill(pid, 0)
  } catch {
    return false
  }
}
const until = async (check: () => boolean) => {
  for (let i = 0; i < 100 && !check(); i++) await new Promise((resolve) => setTimeout(resolve, 20))
  assert.ok(check())
}

/** Reads until the answer has these words. */
async function readUntil(answer: Response, words: string) {
  const reader = answer.body!.getReader()
  for (;;) {
    const { done, value } = await reader.read()
    assert.ok(!done, `The answer ended before "${words}"`)
    if (new TextDecoder().decode(value).includes(words)) return reader
  }
}

test('an answer comes in pieces, in order, and nothing comes twice', async () => {
  const events = await ask(await openPlan(), randomUUID(), 'How many doors? USE look USE ask `TITLE` USE ask `WRONG`')
  assert.equal(textOf(events), 'Let me see.\n\nThere are 12 doors.')
  assert.deepEqual(events.filter(({ type }) => type !== 'text'), [
    { type: 'step', step: { id: 1, tool: 'look' } }, { type: 'step-end', id: 1, failed: false },
    { type: 'step', step: { id: 2, tool: 'ask', kind: 'count', title: 'Count the doors' } }, { type: 'step-end', id: 2, failed: false },
    { type: 'step', step: { id: 3, tool: 'ask' } }, { type: 'step-end', id: 3, failed: true },
    { type: 'end', cost: 0.0312 },
  ])
  // The words before a tool are shown before it.
  assert.equal(events[0]?.type, 'text')
  assert.ok(events.length <= 11, `${events.length} pieces is too many for the page`)
})

test('Claude Code starts sealed, and the question and the key are not in its arguments', async () => {
  await ask(await openPlan(), randomUUID(), '/etc/passwd SECRET WORDS')
  const { args, question, env, attachments } = starts().at(-1)!
  const after = (name: string) => args[args.indexOf(name) + 1]
  assert.equal(after('--tools'), '')
  assert.equal(after('--setting-sources'), '')
  assert.equal(after('--permission-mode'), 'dontAsk')
  assert.equal(after('--allowedTools'), 'mcp__drawing__look,mcp__drawing__ask,mcp__drawing__show,mcp__drawing__ask_person')
  for (const flag of ['--strict-mcp-config', '--disable-slash-commands', '--no-chrome']) assert.ok(args.includes(flag), flag)
  assert.equal(attachments, '1')
  assert.ok(!env.includes('ANTHROPIC_API_KEY'))
  assert.ok(!args.join(' ').includes('SECRET WORDS') && !args.join(' ').includes('Bearer'))
  assert.ok(!question.startsWith('/'))
})

test('nothing goes on when Claude Code has a tool that it must not have', async () => {
  const events = await ask(await openPlan(), randomUUID(), 'UNSEALED')
  assert.equal(problemOf(events)?.code, 'AI_NOT_SEALED')
  assert.equal(textOf(events), '')
  await until(() => !isRunning(starts().at(-1)!.pid))
})

test('the models come from Claude Code, and the person chooses the model and the effort', async () => {
  const status = async () => {
    const { program, programs, ...rest } = (await (await request('/assistant')).json()) as AiStatus
    assert.equal(program, 'claude')
    assert.ok(Array.isArray(programs) && programs.length >= 1)
    return rest
  }
  const efforts = ['low', 'high']
  assert.deepEqual(await status(), {
    state: 'ready', model: 'sonnet', models: [
      { id: 'opus', name: 'Opus 5.6', efforts, isOlder: false },
      { id: 'sonnet', name: 'Sonnet 5.6', efforts, isOlder: false },
      { id: 'claude-haiku-4-5', name: 'Haiku 4.5', efforts: [], isOlder: true },
    ],
  })
  process.env.STAND_IN_NO_MODELS = '1'
  assert.deepEqual(await status(), { state: 'ready' }, 'an older Claude Code has no list')
  delete process.env.STAND_IN_NO_MODELS

  const [doc, chat] = [await openPlan(), randomUUID()]
  const chosen = () => {
    const { args } = starts().at(-1)!
    return ['--model', '--effort'].map((name) => (args.includes(name) ? args[args.indexOf(name) + 1] : null))
  }
  await ask(doc, chat, 'Hello')
  assert.deepEqual(chosen(), ['sonnet', null])
  await ask(doc, chat, 'Hello', { model: 'opus', effort: 'high' })
  assert.deepEqual(chosen(), ['opus', 'high'])
  assert.ok(starts().at(-1)!.args.includes('--resume'), 'the chat goes on with another model')

  // The list is empty now, so Claude Code itself decides.
  assert.equal(problemOf(await ask(doc, chat, 'Hello', { model: 'other' })), undefined)
  await status()
  await ask(doc, chat, 'Hello', { effort: 'low' })
  assert.deepEqual(chosen(), ['sonnet', 'low'])
  // The page has a newer list than the one we know.
  process.env.STAND_IN_FEW_MODELS = '1'
  await status()
  delete process.env.STAND_IN_FEW_MODELS
  assert.equal(problemOf(await ask(doc, chat, 'Hello', { model: 'sonnet' })), undefined)
  const count = starts().length
  for (const more of [{ model: 'other' }, { model: 'opus', effort: 'huge' }, { model: 'claude-haiku-4-5', effort: 'low' }, { effort: 'huge' }]) {
    assert.equal(problemOf(await ask(doc, chat, 'Hello', more))?.code, 'AI_MODEL', JSON.stringify(more))
  }
  assert.equal(starts().length, count, 'nothing goes to the AI')
  process.env.STAND_IN_FEW_MODELS = '1'
  await status()
  await ask(doc, chat, 'Hello', { effort: 'low' })
  assert.deepEqual(chosen(), ['opus', 'low'], 'the model that the page shows is the one that answers')
  delete process.env.STAND_IN_FEW_MODELS
  await status()
})

test('a question that is stopped while the list of models is read again does nothing later', async () => {
  const [doc, chat, other] = [await openPlan(), randomUUID(), randomUUID()]
  const workDir = path.dirname(getDoc(doc).dir)
  process.env.STAND_IN_FEW_MODELS = '1'
  await aiStatus()
  delete process.env.STAND_IN_FEW_MODELS
  process.env.STAND_IN_STATUS = 'late'
  const folders = readdirSync(workDir).length
  const stopped = [await send(doc, chat, 'Hello', { model: 'sonnet' }), await send(doc, other, 'Hello', { model: 'sonnet' })]
  await stopped[0]!.body!.cancel()
  await request(`/chats/${other}`, { method: 'DELETE' })
  const reader = await readUntil(await send(doc, chat, 'FOREVER', { model: 'opus' }), 'and on')
  assert.equal(problemOf(eventsOf(await stopped[1]!.text()))?.code, 'AI_CHAT_LOST')
  await new Promise((resolve) => setTimeout(resolve, 200))
  delete process.env.STAND_IN_STATUS
  assert.ok(isRunning(starts().at(-1)!.pid), 'the next answer goes on')
  assert.equal(readdirSync(workDir).length, folders + 2, 'only the chat that answers is open')
  await reader.cancel()
})

test('web search is only there when the person turned it on', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const allowed = () => {
    const { args, question } = starts().at(-1)!
    return [args[args.indexOf('--tools') + 1], args[args.indexOf('--allowedTools') + 1]!.includes('WebSearch'), /search is off/.test(question)]
  }
  const off = await ask(doc, chat, 'SEARCH')
  assert.deepEqual(allowed(), ['', false, true])
  assert.ok(!off.some(({ type }) => type === 'step'))
  await ask(doc, chat, 'SEARCH', { search: 'yes' })
  assert.deepEqual(allowed(), ['', false, true])
  const on = await askAndReply(doc, chat, 'SEARCH USE look', [{ permission: 'once' }], { search: true })
  assert.deepEqual(allowed(), ['WebSearch', false, false])
  assert.deepEqual(on.filter(({ type }) => type.startsWith('step')), [
    { type: 'step', step: { id: 1, tool: 'search', title: 'usual door width' } }, { type: 'step-end', id: 1, failed: false },
    { type: 'step', step: { id: 2, tool: 'look' } }, { type: 'step-end', id: 2, failed: false },
  ])
})

test('look gives the real numbers, and ask says what is wrong with a script', async () => {
  await ask(await openPlan(), randomUUID(), 'USE look USE ask `EXTRA` USE ask `return 2` USE ask `LONG` USE ask `WRONG` USE ask `CRASH` USE ask `return 3`')
  const [look, first, second, long, wrong, crash, again] = results().slice(-7)
  const seen = JSON.parse(look!.content[0]!.text) as Json
  assert.deepEqual(
    [seen.file, seen.sheet, seen.otherSheets, seen.unit, seen.objects, seen.blocks],
    ['plan.dxf', 'Model', ['A1'], 'Millimeters', 3, [{ name: 'DOOR', count: 12, layers: ['door'] }]],
  )
  const files = (result = first) => (JSON.parse(result!.content[0]!.text) as { files: string[] }).files
  assert.equal(files().length, 2)
  assert.equal(files(second).length, 1, 'a file that a script wrote must go')
  assert.ok(long!.isError && /too long/.test(long!.content[0]!.text))
  assert.deepEqual(wrong, { content: [{ type: 'text', text: 'x is not defined\n1 | x' }], isError: true })
  assert.ok(crash!.isError)
  assert.equal(files(again).length, 1, 'the CAD program starts again after a crash')
})

/** What the last scripts found when they started. */
const found = (count: number) => results().slice(-count).map(({ content }) => {
  const { drawing, files } = JSON.parse(content[0]!.text) as { drawing: string; files: string[] }
  return { drawing, files: files.length }
})
const GOOD = { drawing: '0\nEOF\n', files: 1 }

test('show tells the page the place, in this version of the drawing, and the AI what was not found', async () => {
  const doc = await openPlan()
  const events = await ask(doc, randomUUID(), 'USE show `{"title":"The wall","handles":["A1","EE"]}` USE show `{"title":"Nothing","handles":["EE"]}`')
  assert.deepEqual(events.filter(({ type }) => type.startsWith('step')), [
    { type: 'step', step: { id: 1, tool: 'show', title: 'The wall' } },
    { type: 'step-end', id: 1, failed: false, shown: { docId: doc, layout: 'Model', box: [0, 0, 5, 0], handles: ['A1'], count: 1, missing: 1 } },
    { type: 'step', step: { id: 2, tool: 'show', title: 'Nothing' } },
    { type: 'step-end', id: 2, failed: true },
  ])
  const [found, lost] = results().slice(-2)
  assert.deepEqual(JSON.parse(found!.content[0]!.text), { area: [0, 0, 5, 0], objects: 1, notFound: ['EE'], notFoundCount: 1 })
  assert.equal(lost!.isError, true)
  assert.match(lost!.content[0]!.text, /None of these handles/)
})

test('every script gets the drawing as it is, whatever the one before did to it', async () => {
  for (const harm of ['OVERWRITE', 'DELETE', 'RENAME', 'LINK', 'FOLDER', 'EXTRA', 'OVERWRITE CRASH', 'DELETE CRASH']) {
    const [doc, chat] = [await openPlan(), randomUUID()]
    await ask(doc, chat, `USE ask \`${harm}\` USE look USE ask \`1\``)
    const [, look] = results().slice(-3)
    assert.equal((JSON.parse(look!.content[0]!.text) as Json).objects, 3, harm)
    assert.deepEqual(found(1), [GOOD], harm)
    await ask(doc, chat, `USE ask \`${harm}\``)
    await ask(doc, chat, 'USE ask `1`')
    assert.deepEqual(found(1), [GOOD], `${harm}, in the next answer`)
    assert.equal(readFileSync(getDoc(doc).file, 'utf8'), GOOD.drawing, harm)
  }
})

test('scripts that are asked at once run one after the other, and share nothing', async () => {
  await ask(await openPlan(), randomUUID(), 'AT ONCE `SLOW OVERWRITE` `SLOW EXTRA` `DELETE` `1`')
  // The files are counted when a script ends, so the ones that write or delete see their own work.
  assert.deepEqual(found(4), [GOOD, { ...GOOD, files: 2 }, { ...GOOD, files: 0 }, GOOD])
})

test('a script that is stopped after it changed the copy leaves no trace', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const reader = await readUntil(await send(doc, chat, 'USE ask `OVERWRITE EXTRA HANG`'), '"step"')
  const workDir = path.dirname(getDoc(doc).dir)
  await until(() => readdirSync(workDir, { recursive: true }).some((name) => path.basename(String(name)) === 'extra.dxf'))
  await reader.cancel()
  await ask(doc, chat, 'USE ask `1`')
  assert.deepEqual(found(1), [GOOD])
})

test('the next question goes on with the chat, and uses the new version after an edit', async () => {
  const [one, two, chat] = [await openPlan(), await openPlan(), randomUUID()]
  const copyNow = () => (JSON.parse(results().at(-1)!.content[0]!.text) as { files: string[] }).files
  await ask(one, chat, 'USE ask `1`')
  const [first] = copyNow()
  await ask(one, chat, 'USE ask `2`')
  assert.deepEqual(copyNow(), [first])
  await ask(two, chat, 'USE ask `3`')
  assert.equal(copyNow().length, 1)
  assert.notEqual(copyNow()[0], first)

  const [a, b, c] = starts().slice(-3)
  assert.equal(b!.args[b!.args.indexOf('--resume') + 1], a!.args[a!.args.indexOf('--session-id') + 1])
  assert.deepEqual(c!.memory.map((question) => /`(\d)`/.exec(question)![1]), ['1', '2', '3'])
  for (const { args, cwd } of [b!, c!]) {
    assert.ok(args.includes('--fork-session'), 'the memory before it stays as it is')
    assert.equal(cwd, a!.cwd, 'so all of it is forgotten together')
  }
  assert.ok(!/changed/.test(b!.question))
  assert.match(c!.question, /changed/)
})

test('Stop ends the program, and the chat can go on', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const answer = await send(doc, chat, 'FOREVER')
  const reader = answer.body!.getReader()
  await reader.read()
  const { pid } = starts().at(-1)!
  assert.ok(isRunning(pid))
  await reader.cancel()
  await until(() => !isRunning(pid))
  assert.equal(problemOf(await ask(doc, chat, 'Hello')), undefined)
  // Nobody knows how much of the stopped answer the AI remembers.
  assert.match(starts().at(-1)!.question, /may have changed/)
  await ask(doc, chat, 'Hello')
  assert.ok(!/changed/.test(starts().at(-1)!.question))

  // A question while an answer still comes takes its place.
  const old = send(doc, chat, 'FOREVER')
  const oldText = (async () => (await old).text())()
  await until(() => starts().at(-1)!.question.includes('FOREVER'))
  assert.equal(problemOf(await ask(doc, chat, 'Hello again')), undefined)
  assert.equal(problemOf(eventsOf(await oldText)), undefined)
})

test('going back makes the AI forget the later questions, and the earlier ones stay', async () => {
  const [doc, chat, other, [one, two, three, again]] = [await openPlan(), randomUUID(), await openPlan(), Array.from({ length: 4 }, () => randomUUID())]
  const remembered = () => starts().at(-1)!.memory.map((question) => question.split('\n').at(-1))
  await ask(doc, chat, 'One', { turn: one })
  await ask(doc, chat, 'Two', { turn: two })
  await ask(doc, chat, 'Three', { turn: three })
  await ask(other, chat, 'New two', { turn: again, after: [one] })
  assert.deepEqual(remembered(), ['One', 'New two'])
  assert.match(starts().at(-1)!.question, /changed/, 'the drawing did not go back')
  await ask(other, chat, 'Go on')
  assert.deepEqual(remembered(), ['One', 'New two', 'Go on'])

  // The new question did not begin, so the page has the old ones again.
  assert.equal(problemOf(await ask(doc, chat, 'OLD PROGRAM', { after: [] }))?.code, 'AI_TOO_OLD')
  await ask(doc, chat, 'Four', { after: [one, two, three] })
  assert.deepEqual(remembered(), ['One', 'Two', 'Three', 'Four'])
  await ask(doc, chat, 'New one', { after: [] })
  assert.deepEqual(remembered(), ['New one'])
  assert.ok(!/changed/.test(starts().at(-1)!.question), 'nothing was said before')

  for (const bad of [{ after: 'one' }, { after: ['one'] }, { turn: '--evil' }, { after: Array.from({ length: 101 }, () => one) }]) assert.ok((await send(doc, chat, 'Hello', bad)).status >= 400)
  await request(`/chats/${chat}`, { method: 'DELETE' })
})

test('a stopped answer that was not saved takes nothing else away', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  await ask(doc, chat, 'One')
  const reader = (await send(doc, chat, 'UNSAVED FOREVER')).body!.getReader()
  await reader.read()
  await reader.cancel()
  assert.equal(problemOf(await ask(doc, chat, 'Go on')), undefined)
  assert.deepEqual(starts().at(-1)!.memory.map((question) => question.split('\n').at(-1)), ['One', 'Go on'])
  await request(`/chats/${chat}`, { method: 'DELETE' })
})

test('a script that still runs at Stop does not touch the next version', async () => {
  const [one, two, chat] = [await openPlan(), await openPlan(), randomUUID()]
  const answer = await send(one, chat, 'USE ask `SLOW`')
  const reader = await readUntil(answer, '"step"')
  await new Promise((resolve) => setTimeout(resolve, 100))
  await reader.cancel()
  await ask(two, chat, 'Hello')
  await new Promise((resolve) => setTimeout(resolve, 700))
  await ask(two, chat, 'USE ask `1`')
  assert.equal((JSON.parse(results().at(-1)!.content[0]!.text) as { files: string[] }).files.length, 1)
})

test('a strange character in a drawing text is no end of a line', async () => {
  const events = await ask(await openPlan(), randomUUID(), 'ODD USE ask `ODD`')
  assert.equal(problemOf(events), undefined)
  assert.match(textOf(events), /one\u2028two/)
  assert.match(results().at(-1)!.content[0]!.text, /one\u2028two/)
})

test('the AI does not hear where the files are on this computer', async () => {
  await ask(await openPlan(), randomUUID(), 'USE ask `1` USE ask `WHERE`')
  const [fine, wrong] = results().slice(-2).map(({ content }) => content[0]!.text)
  assert.ok(!fine!.includes(tmpdir()), fine)
  assert.match(wrong!, /^No such file: \.\S*\/other\.dwg$/)
})

test('a chat that ends before its question arrives opens nothing', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const workDir = path.dirname(getDoc(doc).dir)
  const before = [readdirSync(workDir).length, starts().length]
  await request(`/chats/${chat}`, { method: 'DELETE' })
  assert.equal(problemOf(await ask(doc, chat, 'Hello'))?.code, 'AI_CHAT_LOST')
  const other = randomUUID()
  const both = [ask(doc, other, 'Hello'), request(`/chats/${other}`, { method: 'DELETE' })]
  await Promise.all(both)
  const third = randomUUID()
  await (await send(doc, third, 'Hello')).body!.cancel()
  await request(`/chats/${third}`, { method: 'DELETE' })
  await new Promise((resolve) => setTimeout(resolve, 200))
  assert.deepEqual([readdirSync(workDir).length, starts().length], before)
})

test('the oldest of too many chats says that it is gone', async () => {
  const [doc, oldest] = [await openPlan(), randomUUID()]
  await ask(doc, oldest, 'Hello')
  for (let i = 0; i < 13; i++) await ask(doc, randomUUID(), 'Hello')
  assert.equal(problemOf(await ask(doc, oldest, 'Go on'))?.code, 'AI_CHAT_LOST')
  assert.equal(problemOf(await ask(doc, oldest, 'Go on')), undefined)
})

test('twelve chats that answer are never stopped for another one', async () => {
  const doc = await openPlan()
  const workDir = path.dirname(getDoc(doc).dir)
  const busy = await Promise.all(Array.from({ length: 12 }, () => send(doc, randomUUID(), 'FOREVER')))
  const readers = await Promise.all(busy.map((answer) => readUntil(answer, 'and on')))
  const [folders, pids] = [readdirSync(workDir).length, starts().slice(-12).map(({ pid }) => pid)]
  const both = await Promise.all([ask(doc, randomUUID(), 'Hello'), ask(doc, randomUUID(), 'Hello')])
  assert.deepEqual(both.map((events) => problemOf(events)?.code), ['AI_TOO_MANY', 'AI_TOO_MANY'])
  assert.equal(readdirSync(workDir).length, folders)
  assert.ok(pids.every(isRunning), 'nobody was stopped')
  await readers[0]!.cancel()
  await until(() => pids.filter(isRunning).length === 11)
  await new Promise((resolve) => setTimeout(resolve, 100))
  assert.equal(problemOf(await ask(doc, randomUUID(), 'Hello')), undefined, 'there is room again')
  assert.equal(readdirSync(workDir).length, folders, 'the one that was stopped made way')
})

test('there are never more than twelve chats, also when many start at once', async () => {
  const doc = await openPlan()
  const workDir = path.dirname(getDoc(doc).dir)
  const chatFolders = () => readdirSync(workDir).filter((name) => existsSync(path.join(workDir, name, 'work'))).length
  for (let i = 0; i < 14; i++) await ask(doc, randomUUID(), 'Hello')
  assert.equal(chatFolders(), 12)
  await Promise.all(Array.from({ length: 6 }, () => ask(doc, randomUUID(), 'Hello')))
  assert.equal(chatFolders(), 12)
})

test('a chat gives up its place only when nothing of it is left', async () => {
  const doc = await openPlan()
  const workDir = path.dirname(getDoc(doc).dir)
  const chatFolders = () => readdirSync(workDir).filter((name) => existsSync(path.join(workDir, name, 'work'))).length
  const old = Array.from({ length: 12 }, () => randomUUID())
  await Promise.all(old.map(async (chat) => readUntil(await send(doc, chat, 'FOREVER STUBBORN'), 'and on')))
  let most = 0
  const watch = setInterval(() => (most = Math.max(most, chatFolders())), 10)
  const ends = old.map((chat) => request(`/chats/${chat}`, { method: 'DELETE' }))
  const events = await Promise.all(old.map(() => ask(doc, randomUUID(), 'Hello')))
  await Promise.all(ends)
  clearInterval(watch)
  assert.ok(events.every((one) => problemOf(one) === undefined))
  assert.ok(most <= 12, `${most} chats at once`)
})

test('every problem has its own code', async () => {
  const doc = await openPlan()
  const codeOf = async (question: string, chat = randomUUID()) => problemOf(await ask(doc, chat, question))
  assert.equal((await codeOf('SIGNED OUT'))?.code, 'AI_SIGNED_OUT')
  assert.deepEqual(await codeOf('LIMIT'), { code: 'AI_LIMIT', message: 'The limit of the plan is reached.', resetsAt: 1_800_000_000_000 })
  assert.equal((await codeOf('OLD PROGRAM'))?.code, 'AI_TOO_OLD')

  const chat = randomUUID()
  await ask(doc, chat, 'Hello')
  rmSync(`${LOG}.sessions`, { recursive: true })
  assert.equal((await codeOf('Go on', chat))?.code, 'AI_CHAT_LOST')
  assert.equal(await codeOf('Hello', chat), undefined, 'after that the chat starts new')

  process.env.MAIYULAO_CLAUDE_BIN = path.join(temp, 'nothing')
  assert.equal((await codeOf('Hello'))?.code, 'AI_MISSING')
  assert.equal(((await (await request('/assistant')).json()) as AiStatus).state, 'missing')
  process.env.MAIYULAO_CLAUDE_BIN = standIn('claude')
  process.env.STAND_IN_SIGNED_OUT = '1'
  assert.equal(((await (await request('/assistant')).json()) as AiStatus).state, 'signed-out')
  delete process.env.STAND_IN_SIGNED_OUT
  assert.equal(((await (await request('/assistant')).json()) as AiStatus).state, 'ready')
})

test('going back to an answer that Claude Code lost forgets only what was before it', async () => {
  const [doc, chat, first, second] = [await openPlan(), randomUUID(), randomUUID(), randomUUID()]
  const folder = `${LOG}.sessions`
  await ask(doc, chat, 'One', { turn: first })
  const lost = readdirSync(folder)
  await ask(doc, chat, 'Two', { turn: second, after: [first] })
  // All sessions but the newest are gone.
  for (const name of lost) rmSync(path.join(folder, name), { recursive: true })
  const again = (more: Json) => ask(doc, chat, 'Again', more)
  assert.equal(problemOf(await again({ after: [first] }))?.code, 'AI_CHAT_LOST')
  assert.equal(problemOf(await ask(doc, chat, 'Go on', { after: [first, second] })), undefined)
  assert.ok(starts().at(-1)!.memory.some((words) => words.includes('Two')), 'the chat that is still shown is still known')
  assert.equal(problemOf(await again({ after: [first] })), undefined, 'the next try goes on without it')
})

test('an old CAD program is found out before anything goes to the AI', async () => {
  process.env.STAND_IN_OLD_CAD = '1'
  const before = starts().length
  assert.equal(problemOf(await ask(await openPlan(), randomUUID(), 'Hello'))?.code, 'CLI_TOO_OLD')
  delete process.env.STAND_IN_OLD_CAD
  assert.equal(starts().length, before)
})

test('a chat that ends leaves nothing behind', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  await ask(doc, chat, 'USE ask `1`')
  const pid = Number(logged().filter(({ cad }) => cad).at(-1)!.cad)
  const { cwd } = starts().at(-1)!
  const workDir = path.dirname(getDoc(doc).dir)
  const before = readdirSync(workDir).length
  assert.ok(isRunning(pid) && existsSync(cwd))

  await request(`/chats/${chat}/rest`, { method: 'POST' })
  await until(() => !isRunning(pid))
  assert.ok(existsSync(cwd), 'a chat that rests can go on')

  await request(`/chats/${chat}`, { method: 'DELETE' })
  assert.ok(!existsSync(cwd))
  assert.equal(readdirSync(workDir).length, before - 2)
  await until(() => logged().some(({ purge }) => purge === cwd))
})

const lastCad = () => Number(logged().findLast(({ cad }) => cad)!.cad)

test('a chat that ends in the middle of an answer leaves nothing behind either', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const answer = await send(doc, chat, 'USE ask `1` FOREVER STUBBORN')
  await readUntil(answer, 'and on')
  const [{ pid, cwd }, cad] = [starts().at(-1)!, lastCad()]
  assert.ok(isRunning(pid) && isRunning(cad))
  await request(`/chats/${chat}`, { method: 'DELETE' })
  assert.ok(!isRunning(pid) && !existsSync(cwd))
  await until(() => !isRunning(cad))
})

test('Stop also ends a CAD program that hangs', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  process.env.STAND_IN_MUTE_CAD = '1'
  const count = logged().filter(({ cad }) => cad).length
  const answer = await send(doc, chat, 'Hello')
  await until(() => logged().filter(({ cad }) => cad).length > count)
  const start = Date.now()
  await answer.body!.cancel()
  await request(`/chats/${chat}`, { method: 'DELETE' })
  assert.ok(Date.now() - start < 3000)
  delete process.env.STAND_IN_MUTE_CAD
  // A script that never ends.
  const other = randomUUID()
  const reader = await readUntil(await send(doc, other, 'USE ask `HANG`'), '"step"')
  const cad = lastCad()
  await reader.cancel()
  await until(() => !isRunning(cad))
})

test('the key to the tools is for this person only, and is gone after the answer', { skip: process.platform === 'win32' }, async () => {
  await ask(await openPlan(), randomUUID(), 'Hello')
  const { args, keyMode } = starts().at(-1)! as unknown as { args: string[]; keyMode: number }
  assert.equal(keyMode, 0o600)
  assert.ok(!existsSync(args[args.indexOf('--mcp-config') + 1]!))
})

test('look tells what the person has selected, and never the place of the file', async () => {
  const doc = await openPlan()
  await ask(doc, randomUUID(), 'USE look', { selected: ['A2', 'FF'] })
  const { selected } = JSON.parse(results().at(-1)!.content[0]!.text) as { selected: Json }
  assert.deepEqual(selected, { count: 1, objects: [{ handle: 'A2', type: 'LINE', layer: 'Wall', length: 5 }] })
  process.env.STAND_IN_NO_FILE = '1'
  await ask(await openPlan(), randomUUID(), 'USE look')
  delete process.env.STAND_IN_NO_FILE
  const { content, isError } = results().at(-1)!
  assert.ok(isError && !content[0]!.text.includes(path.dirname(getDoc(doc).dir)), content[0]!.text)
})

test('a request that makes no sense never starts anything', async () => {
  const [doc, before] = [await openPlan(), starts().length]
  assert.equal((await request('/chats/anything', { method: 'DELETE' })).status, 422)
  const codeOf = async (more: Json) => ((await (await send(doc, randomUUID(), 'Hello', more)).json()) as { code: string }).code
  for (const more of [{ service: undefined }, { service: '' }, { chat: '../x' }, { chat: 5 }, { question: ' ' }, { question: null }, { selected: 'A' }, { model: '--tools' }, { model: 'a b' }, { effort: 5 }]) assert.equal(await codeOf(more), 'BAD_REQUEST', JSON.stringify(more))
  assert.equal(await codeOf({ layout: '' }), 'BAD_NAME')
  assert.equal(await codeOf({ question: 'x'.repeat(8001) }), 'REQUEST_TOO_BIG')
  assert.equal((await request(`/docs/${doc}/ask`, { method: 'POST', headers: { ...headers, 'sec-fetch-site': 'cross-site' } })).status, 403)
  assert.equal(starts().length, before)
})

/** Reads the answer as it comes, and replies to what the AI asks, or does something else. Stops when there is no reply left. */
async function askAndReply(id: string, chat: string, question: string, replies: (Json | ((path: string) => unknown))[], more: Json = {}) {
  const events: ChatEvent[] = []
  const lines = (await send(id, chat, question, more)).body!.pipeThrough(new TextDecoderStream())
  let left = ''
  for await (const piece of lines) {
    const all = (left + piece).split('\n')
    left = all.pop()!
    for (const event of all.map((line) => JSON.parse(line) as ChatEvent)) {
      events.push(event)
      if (event.type !== 'request') continue
      const path = `/chats/${chat}/requests/${event.request.id}`
      const wrong = event.request.kind === 'search' ? [{ answers: [] }] : [{ permission: 'once' }, { answers: [[]] }, { answers: [[' ']] }]
      for (const body of wrong) assert.equal((await request(path, { method: 'POST', body: JSON.stringify(body) })).status, 422, 'a reply of the other kind, or without words')
      const reply = replies.shift()
      if (typeof reply === 'function') await reply(path)
      else if (reply) assert.equal((await request(path, { method: 'POST', body: JSON.stringify(reply) })).status, 200)
      else return events
    }
  }
  return events
}

const idOf = (events: ChatEvent[]) => {
  const asked = events.find((event) => event.type === 'request')
  return asked?.type === 'request' ? asked.request.id : assert.fail('no request')
}
const lateReply = async (chat: string, id: unknown) => (await request(`/chats/${chat}/requests/${id}`, { method: 'POST', body: '{"answers":[]}' })).status

test('the AI waits for the reply of the person, and gets it in their words', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const events = await askAndReply(doc, chat, 'INTERVIEW', [{ answers: [['Inside the walls'], ['Area', 'and the height'], null] }])
  const asked = events.find((event) => event.type === 'request')
  assert.ok(asked?.type === 'request' && asked.request.kind === 'questions')
  assert.deepEqual(asked.request.questions.map(({ several, choices }) => [several, choices.length]), [[false, 3], [true, 4], [false, 0]])
  const said = JSON.parse(logged().findLast((entry) => entry.replied)!.replied as string) as { answer: unknown }[]
  assert.deepEqual(said.slice(0, 2).map(({ answer }) => answer), [['Inside the walls'], ['Area', 'and the height']])
  assert.match(String(said[2]?.answer), /^Skipped/)
  assert.equal(problemOf(events), undefined)
  assert.equal(await lateReply(chat, idOf(events)), 422, 'nothing waits any more')
})

test('every search asks first, until the person always allows it in this chat', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const permits = () => logged().filter((entry) => entry.permit).map(({ permit }) => (permit as Json).behavior)
  const before = permits().length
  const no = await askAndReply(doc, chat, 'SEARCH', [{ permission: 'no' }], { search: true })
  assert.deepEqual(no.find((event) => event.type === 'request'), { type: 'request', request: { id: idOf(no), kind: 'search', words: 'usual door width' } })
  assert.deepEqual(no.find((event) => event.type === 'step-end'), { type: 'step-end', id: 1, failed: true })
  await askAndReply(doc, chat, 'SEARCH', [{ permission: 'always' }], { search: true })
  const free = await askAndReply(doc, chat, 'SEARCH', [], { search: true })
  assert.ok(!free.some((event) => event.type === 'request'))
  assert.deepEqual(permits().slice(before), ['deny', 'allow', 'allow'])
  assert.deepEqual((logged().findLast((entry) => entry.permit)!.permit as Json).updatedInput, { query: 'usual door width' }, 'nothing goes out that the person did not see')
  const { args } = starts().at(-1)!
  assert.equal(args[args.indexOf('--permission-prompt-tool') + 1], 'mcp__drawing__permit')
  assert.ok(!args[args.indexOf('--allowedTools') + 1]!.includes('WebSearch'), 'or it would not ask')
})

test('always also allows the searches that wait already, and they leave the page', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  // The second one gets no reply of its own. It has to wait already when the first one gets its reply.
  const always = async (path: string) => {
    await new Promise((resolve) => setTimeout(resolve, 300))
    assert.equal((await request(path, { method: 'POST', body: '{"permission":"always"}' })).status, 200)
  }
  const events = await askAndReply(doc, chat, 'SEARCH TWICE', [always, () => {}], { search: true })
  assert.equal(problemOf(events), undefined)
  assert.equal(events.filter(({ type }) => type === 'request-end').length, 2)
})

test('no other tool can get a permission', async () => {
  const events = await ask(await openPlan(), randomUUID(), 'SEARCH OTHER TOOL', { search: true })
  assert.ok(!events.some(({ type }) => type === 'request'))
  assert.equal((logged().findLast((entry) => entry.permit)!.permit as Json).behavior, 'deny')
})

test('a question goes away when the AI does not wait for it any more', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const events = await ask(doc, chat, 'INTERVIEW GIVES UP')
  assert.equal(problemOf(events), undefined)
  const ended = events.findIndex(({ type }) => type === 'request-end')
  assert.ok(events.slice(ended).some(({ type }) => type === 'text'), 'at once, not with the end of the answer')
  assert.equal(await lateReply(chat, idOf(events)), 422)
})

test('the page hears that the helper is still there while a question waits', async ({ mock }) => {
  mock.timers.enable({ apis: ['setInterval'] })
  const reader = (await send(await openPlan(), randomUUID(), 'INTERVIEW')).body!.pipeThrough(new TextDecoderStream()).getReader()
  while (!(await reader.read()).value!.includes('"request"'));
  mock.timers.tick(15_000)
  assert.equal((await reader.read()).value, '\n')
  await reader.cancel()
})

test('no reply is accepted after the AI program is gone, or after a stop', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  const died = await askAndReply(doc, chat, 'INTERVIEW', [() => process.kill(starts().at(-1)!.pid, 'SIGKILL')])
  assert.ok(problemOf(died))
  assert.equal(await lateReply(chat, idOf(died)), 422)
  const stopped = await askAndReply(doc, chat, 'INTERVIEW', [])
  await until(() => !isRunning(starts().at(-1)!.pid))
  assert.equal(await lateReply(chat, idOf(stopped)), 422)
})

test('two chats never have a question with the same number', async () => {
  const doc = await openPlan()
  const [one, two] = [await askAndReply(doc, randomUUID(), 'INTERVIEW', []), await askAndReply(doc, randomUUID(), 'INTERVIEW', [])]
  assert.notEqual(idOf(one), idOf(two))
})

test('a stop also ends a question that waits', async () => {
  const [doc, chat] = [await openPlan(), randomUUID()]
  await askAndReply(doc, chat, 'INTERVIEW', [])
  const { pid } = starts().at(-1)!
  await request(`/chats/${chat}`, { method: 'DELETE' })
  await until(() => !isRunning(pid))
})

test('nothing is shown when Claude Code does not say which tools it has', async () => {
  const events = await ask(await openPlan(), randomUUID(), 'NO START')
  assert.deepEqual([textOf(events), problemOf(events)?.code], ['', 'AI_NOT_SEALED'])
})

test('a status that hangs is asked once, and ends with the helper', async () => {
  process.env.STAND_IN_STATUS = 'slow'
  const asked = () => logged().filter((entry) => entry.status) as { pid: number }[]
  const count = asked().length
  const both = [aiStatus(), aiStatus()]
  await until(() => asked().length > count)
  assert.equal(asked().length, count + 1)
  stopChats()
  await Promise.all(both)
  assert.ok(!isRunning(asked().at(-1)!.pid))
  delete process.env.STAND_IN_STATUS
})

test('files go to the AI with their names, and others are refused', async () => {
  const doc = await openPlan()
  const data = Buffer.from('x').toString('base64')
  const files = [{ name: 'a.png', type: 'image/png', data }, { name: 'b.pdf', type: 'application/pdf', data }, { name: 'c.csv', type: 'text/plain', data: 'a,b' }]
  await ask(doc, randomUUID(), 'What is in these?', { files })
  const { content, question } = starts().at(-1)! as unknown as { content: Json[]; question: string }
  assert.deepEqual(content, [
    { type: 'text', text: 'Picture "a.png":' }, { type: 'image', source: { type: 'base64', media_type: 'image/png', data } },
    { type: 'document', title: 'b.pdf', source: { type: 'base64', media_type: 'application/pdf', data } },
    { type: 'document', title: 'c.csv', source: { type: 'text', media_type: 'text/plain', data: 'a,b' } },
  ])
  assert.match(question, /added 3 files/)
  for (const bad of [[{ name: 'x', type: 'text/html', data: 'a' }], [{ name: 'x', type: 'image/png', data: '<svg>' }], [null], 'x']) {
    assert.equal((await send(doc, randomUUID(), 'What?', { files: bad })).status, 422)
  }
  const large = { name: 'x', type: 'application/pdf', data: 'A'.repeat(8 * 1024 * 1024) }
  for (const many of [[large, large, large], [{ name: 'x', type: 'text/plain', data: 'a'.repeat(MAX_FILE_TEXT + 1) }]]) {
    assert.equal((await send(doc, randomUUID(), 'What?', { files: many })).status, 422)
  }
  assert.equal((await send(doc, randomUUID(), 'What?', { files: Array.from({ length: 11 }, () => files[2]) })).status, 422)
})

const post = (url: string, body: Json, init: RequestInit = {}) => request(url, { method: 'POST', body: JSON.stringify(body), ...init })
const status = async () => (await (await request('/assistant')).json()) as AiStatus
/** The code of what went wrong, or undefined when the person is signed in. */
const signInProblem = async (answer: Response | Promise<Response>) => (JSON.parse((await (await answer).text()).trim().split('\n').at(-1)!) as { problem?: { code: string } }).problem?.code
const logins = () => logged().filter((entry) => entry.login)

test('the page starts the sign-in of Claude Code, and knows then who pays', async () => {
  process.env.STAND_IN_SIGNED_OUT = '1'
  assert.equal((await status()).state, 'signed-out')
  assert.equal((await post('/assistant/sign-in', { way: '--bad' })).status, 422)
  for (const [way, option, pays] of [['plan', '--claudeai', 'plan'], ['console', '--console', 'use']]) {
    assert.equal(await signInProblem(post('/assistant/sign-in', { way })), undefined)
    assert.equal(logins().at(-1)?.login, option)
    const { state, pays: who } = await status()
    assert.deepEqual([state, who], ['ready', pays])
  }
  rmSync(`${LOG}.signed-in`)
  delete process.env.STAND_IN_SIGNED_OUT
})

test('a sign-in that is cancelled, refused or replaced leaves no program behind', async () => {
  Object.assign(process.env, { STAND_IN_SIGNED_OUT: '1', STAND_IN_LOGIN: 'slow' })
  const count = logins().length
  const first = post('/assistant/sign-in', { way: 'plan' })
  await until(() => logins().length === count + 1)
  const leave = new AbortController()
  const second = post('/assistant/sign-in', { way: 'plan' }, { signal: leave.signal })
  await until(() => logins().length === count + 2)
  assert.equal(await signInProblem(first), 'CANCELLED', 'the second one takes over')
  leave.abort()
  await Promise.resolve(second).catch(() => {})
  await until(() => logins().slice(count).every(({ pid }) => !isRunning(pid as number)))

  process.env.STAND_IN_LOGIN = 'no'
  assert.equal(await signInProblem(post('/assistant/sign-in', { way: 'plan' })), 'AI_SIGN_IN_FAILED')
  process.env.STAND_IN_LOGIN = 'nothing'
  assert.equal(await signInProblem(post('/assistant/sign-in', { way: 'plan' })), 'AI_SIGN_IN_FAILED', 'it ended well, but nobody is signed in')
  const { signInWith } = await import('./claude/signIn.ts')
  process.env.STAND_IN_LOGIN = 'slow'
  await assert.rejects(signInWith(standIn('claude'), 'plan', new AbortController().signal, 300), { code: 'AI_SIGN_IN_LATE' })
  // A browser that it started may go on, and keeps what the program printed to open.
  process.env.STAND_IN_LOGIN = 'browser'
  const start = Date.now()
  await signInWith(standIn('claude'), 'plan', new AbortController().signal)
  assert.ok(Date.now() - start < 3000)
  const browser = logged().findLast((entry) => entry.browser)!.browser as number
  stopChats()
  await new Promise((resolve) => setTimeout(resolve, 50))
  await closeChats(2000)
  assert.ok(isRunning(browser), 'the browser belongs to the person')
  process.kill(browser)
  rmSync(`${LOG}.signed-in`)
  delete process.env.STAND_IN_LOGIN
  delete process.env.STAND_IN_SIGNED_OUT
})

test('after a sign-in, an answer from before it does not count', async () => {
  Object.assign(process.env, { STAND_IN_SIGNED_OUT: '1', STAND_IN_STATUS: 'slow' })
  const count = logged().filter((entry) => entry.status).length
  const before = aiStatus()
  await until(() => logged().filter((entry) => entry.status).length > count)
  delete process.env.STAND_IN_STATUS
  await signInProblem(post('/assistant/sign-in', { way: 'plan' }))
  assert.notEqual(aiStatus(), before)
  process.env.STAND_IN_KEY_SOURCE = '/login managed key'
  assert.equal((await aiStatus()).state, 'ready')
  stopChats()
  await before
  assert.equal((await status()).pays, 'use', 'a key of the Console is no plan')
  rmSync(`${LOG}.signed-in`)
  delete process.env.STAND_IN_KEY_SOURCE
  delete process.env.STAND_IN_SIGNED_OUT
})

test('an answer says what it cost itself, although Claude Code counts the whole chat', async () => {
  const [doc, chat, first] = [await openPlan(), randomUUID(), randomUUID()]
  const cost = async (more: Json = {}) => {
    const end = (await ask(doc, chat, 'Hello', more)).at(-1)
    return end?.type === 'end' && end.cost?.toFixed(4)
  }
  assert.deepEqual([await cost({ turn: first }), await cost(), await cost(), await cost({ after: [first] })], Array(4).fill('0.0312'))
})

test('an answer on a plan has no price, also when the person pays for each use later', async () => {
  Object.assign(process.env, { STAND_IN_SIGNED_OUT: '1' })
  await signInProblem(post('/assistant/sign-in', { way: 'plan' }))
  assert.equal((await status()).pays, 'plan')
  const end = (await ask(await openPlan(), randomUUID(), 'Hello')).at(-1)!
  assert.deepEqual([end.type, 'cost' in end && end.cost], ['end', false])
  rmSync(`${LOG}.signed-in`)
  delete process.env.STAND_IN_SIGNED_OUT
  await status()
})

test('the settings are in one file for every browser, and only what makes sense counts', async () => {
  const file = process.env.MAIYULAO_WEB_SETTINGS!
  const read = async () => (await request('/assistant/settings')).json()
  const change = async (body: Json) => (await post('/assistant/settings', body)).status
  assert.deepEqual(await read(), { agreed: [], search: false })
  assert.ok(!existsSync(file), 'reading writes nothing')
  // At the same time, as from two windows.
  await Promise.all([change({ agree: 'Anthropic' }), change({ model: 'opus' }), change({ effort: 'high' }), change({ search: true }), change({ agree: 'Anthropic' })])
  assert.deepEqual(await read(), { agreed: ['Anthropic'], search: true, model: 'opus', effort: 'high' })
  await change({ effort: null })
  assert.deepEqual(await read(), { agreed: ['Anthropic'], search: true, model: 'opus' })
  for (const bad of [{ model: '--evil' }, { search: 'yes' }, { agree: '' }, { agree: 'x'.repeat(300) }, { effort: 3 }]) assert.equal(await change(bad), 422)
  if (process.platform !== 'win32') assert.equal(statSync(file).mode & 0o777, 0o600)

  writeFileSync(file, JSON.stringify({ notice: 1, agreed: [1, 'Anthropic'], search: 'on', later: { kept: true } }))
  assert.deepEqual(await read(), { agreed: ['Anthropic'], search: false })
  await change({ search: true })
  assert.deepEqual((JSON.parse(readFileSync(file, 'utf8')) as Json).later, { kept: true }, 'a newer version wrote this')
  writeFileSync(file, JSON.stringify({ agreed: ['Anthropic'] }))
  assert.deepEqual(await read(), { agreed: [], search: false }, 'they agreed to a notice that said less')
  // Notepad puts a mark at the start.
  writeFileSync(file, '\uFEFF{ "search": true }')
  assert.deepEqual(await read(), { agreed: [], search: true })
  writeFileSync(file, '{ oops')
  assert.deepEqual(await read(), { agreed: [], search: false })
  assert.ok(!existsSync(`${file}.broken`), 'reading changes nothing')
  await change({ search: true })
  assert.equal(readFileSync(`${file}.broken`, 'utf8'), '{ oops')
  assert.deepEqual(readdirSync(path.dirname(file)).sort(), ['web.json', 'web.json.broken'])
  // Some people keep such files in another folder.
  const real = path.join(temp, 'dotfiles.json')
  renameSync(file, real)
  symlinkSync(real, file)
  await change({ search: false })
  assert.ok(lstatSync(file).isSymbolicLink())
  assert.equal((JSON.parse(readFileSync(real, 'utf8')) as Json).search, false)
})

test('nothing goes to a service that the person did not agree to', async () => {
  const [doc, settings, count] = [await openPlan(), path.join(temp, 'settings.json'), starts().length]
  writeFileSync(settings, JSON.stringify({ env: { ANTHROPIC_BASE_URL: 'https://ai.example.com', ANTHROPIC_AUTH_TOKEN: 'token' } }))
  assert.equal(problemOf(await ask(doc, randomUUID(), 'Hello'))?.code, 'AI_OTHER_SERVICE')
  assert.equal(starts().length, count, 'the program did not start')
  assert.equal(problemOf(await ask(doc, randomUUID(), 'Hello', { service: 'ai.example.com' })), undefined)
  // A yes to a cloud is not a yes to another server that stands in front of it.
  writeFileSync(settings, JSON.stringify({ env: { CLAUDE_CODE_USE_BEDROCK: '1', ANTHROPIC_BEDROCK_BASE_URL: 'https://gateway.example.com' } }))
  const before = starts().length
  assert.equal(problemOf(await ask(doc, randomUUID(), 'Hello', { service: 'Amazon Bedrock' }))?.code, 'AI_OTHER_SERVICE')
  assert.equal(starts().length, before, 'the program did not start')
  assert.equal(problemOf(await ask(doc, randomUUID(), 'Hello', { service: 'Amazon Bedrock (gateway.example.com)' })), undefined)
  rmSync(settings)
  assert.equal((await send(doc, randomUUID(), 'Hello', { service: 3 })).status, 422)
})

test('a changed AI service gets no question before the person agrees to it', async () => {
  const doc = await openPlan()
  await aiStatus()
  const before = starts().length
  for (const model of [undefined, 'previous-model']) {
    const events = await ask(doc, randomUUID(), 'How many?', { service: 'other.example.com', model })
    assert.equal(problemOf(events)?.code, 'AI_OTHER_SERVICE')
  }
  assert.equal(starts().length, before)
})

test('only explicit skips and the right number of answers can finish an interview', async () => {
  const check = async (path: string) => {
    const reply = (answers: unknown[]) => request(path, { method: 'POST', body: JSON.stringify({ answers }) })
    const malformed = [[], [null], [null, null, null, null], [['one', 'two'], null, null], [null, null, ['yes', 'no']]]
    for (const answers of malformed) assert.equal((await reply(answers)).status, 422)
    assert.equal((await reply([null, null, null])).status, 200)
  }
  const events = await askAndReply(await openPlan(), randomUUID(), 'INTERVIEW', [check])
  assert.equal(problemOf(events), undefined)
})

test('identical searches that finish out of order keep separate decisions', async () => {
  for (const second of ['once', 'no']) {
    const replies = [{ permission: 'no' }, { permission: second }]
    const events = await askAndReply(await openPlan(), randomUUID(), 'SEARCH TWICE', [...replies], { search: true })
    const results = events.filter((event) => event.type === 'step-end')
    assert.equal(results.length, 2)
    assert.deepEqual(results.map(({ failed }) => failed), [second === 'no', true])
    const requests = events.filter((event) => event.type === 'request')
    assert.deepEqual(events.filter((event) => event.type === 'request-end'),
      requests.map(({ request }, i) => ({ type: 'request-end', id: request.id, reply: replies[i] })))
  }
})

test('closing also stops a sign-in, and starts none meanwhile', async () => {
  Object.assign(process.env, { STAND_IN_SIGNED_OUT: '1', STAND_IN_LOGIN: 'slow' })
  const count = logins().length
  const waiting = post('/assistant/sign-in', { way: 'plan' })
  await until(() => logins().length === count + 1)
  const closing = closeChats(5000)
  assert.equal(await signInProblem(post('/assistant/sign-in', { way: 'plan' })), 'HELPER_DOWN')
  await closing
  assert.equal(await signInProblem(waiting), 'CANCELLED')
  assert.equal(logins().length, count + 1)
  assert.ok(!isRunning(logins().at(-1)!.pid as number))
  delete process.env.STAND_IN_LOGIN
  delete process.env.STAND_IN_SIGNED_OUT
})

test('a file that the AI refused does not stay in the chat, and Try again does not send files twice', async () => {
  const [doc, chat, [one, two, three, four, again]] = [await openPlan(), randomUUID(), Array.from({ length: 5 }, () => randomUUID())]
  const files = [{ name: 'locked.pdf', type: 'application/pdf', data: 'JVBERi0=' }]
  await ask(doc, chat, 'First', { turn: one, after: [] })
  assert.equal(problemOf(await ask(doc, chat, 'REFUSED FILE', { turn: two, after: [one], files }))?.code, 'AI_TOO_MUCH')
  // The page keeps the failed question on the screen, and counts it.
  await ask(doc, chat, 'Third', { turn: three, after: [one, two] })
  assert.deepEqual(starts().at(-1)!.memory.map((words) => words.split('\n').at(-1)), ['First', 'Third'])
  assert.equal(problemOf(await ask(doc, chat, 'LIMIT', { turn: four, after: [one, two, three], files }))?.code, 'AI_LIMIT')
  await ask(doc, chat, 'Fourth', { turn: again, after: [one, two, three] })
  assert.deepEqual(starts().at(-1)!.memory.map((words) => words.split('\n').at(-1)), ['First', 'Third', 'Fourth'])
})
