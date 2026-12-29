import assert from 'node:assert/strict'
import { afterEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { ChatEvent, Shown } from '../../../shared/chat.ts'
import type { DraftNews } from '../../lib/types.ts'

// React looks for these when it loads, so everything with React in it is loaded after them.
const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement, useLayoutEffect } = await import('react')
const { createRoot } = await import('react-dom/client')
const { useChat } = await import('./useChat.ts')
const { answerText, costOf } = await import('./messages.ts')

type Options = Parameters<typeof useChat>[0]
type Message = ReturnType<typeof useChat>['messages'][number]
type Call = { url: string; body: Record<string, unknown>; signal?: AbortSignal; sendRaw: (text: string) => Promise<void>; send: (...events: ChatEvent[]) => Promise<void>; close: () => Promise<void>; /** Without waiting until React has done everything. */ sendLater: (event: ChatEvent) => Promise<void> }

const calls: Call[] = []
/** The next requests do not arrive. */
let isDown = false
globalThis.fetch = (async (url: string, init: RequestInit) => {
  let stream!: ReadableStreamDefaultController<Uint8Array>
  const body = new ReadableStream<Uint8Array>({ start: (controller) => void (stream = controller) })
  init.signal?.addEventListener('abort', () => stream.error(new DOMException('Stopped', 'AbortError')))
  const step = (work: () => void) => act(async () => {
    work()
    await new Promise((resolve) => setTimeout(resolve, 5))
  })
  calls.push({
    url: `${init.method} ${url}`,
    body: init.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {},
    signal: init.signal ?? undefined,
    sendRaw: (words) => step(() => stream.enqueue(new TextEncoder().encode(words))),
    // Cut in the middle of a line, as a network does.
    send: (...events) => step(() => {
      const bytes = new TextEncoder().encode(events.map((event) => `${JSON.stringify(event)}\n`).join(''))
      stream.enqueue(bytes.slice(0, 9))
      stream.enqueue(bytes.slice(9))
    }),
    close: () => step(() => stream.close()),
    sendLater: async (event) => {
      stream.enqueue(new TextEncoder().encode(`${JSON.stringify(event)}\n`))
      await new Promise((resolve) => setImmediate(resolve))
    },
  })
  if (isDown) throw new TypeError('no network')
  return new Response(url.includes('/ask') ? body : '{}')
}) as typeof fetch
const asks = () => calls.filter(({ url }) => url.includes('/ask'))
const others = () => calls.filter(({ url }) => !url.includes('/ask')).map(({ url }) => url.replace(/[0-9a-f-]{36}/, 'ID'))

const written = (text: string, files: Message['files'] = []) => ({ question: text, text, mentions: [], files })
const undone: Message[] = []
const followed: { place: Shown; turn: string }[] = []
const started: string[] = []
const drafted: DraftNews[] = []

let leave = () => {}
afterEach(() => {
  leave()
  calls.length = 0
  isDown = false
  undone.length = 0
  followed.length = 0
  started.length = 0
  drafted.length = 0
})
function open(first: Partial<Options> = {}) {
  const now: { chat: ReturnType<typeof useChat> } = { chat: undefined! }
  let options: Options = { about: { docId: 'one', layout: 'Model', selected: [] }, service: 'Anthropic', changing: false, shown: true, onUndone: (message) => undone.push(message), onFollow: (place, turn) => followed.push({ place, turn }), onStart: (turn) => started.push(turn), onDraft: (news) => drafted.push(news), ...first }
  const root = createRoot(window.document.getElementById('root')!)
  /** Runs once, between a new picture of the page and the effects of it. */
  const next: { gap?: () => void } = {}
  const Page = () => {
    now.chat = useChat(options)
    useLayoutEffect(() => {
      const { gap } = next
      next.gap = undefined
      if (gap) queueMicrotask(gap)
    })
    return null
  }
  const drawLater = (more: Partial<Options> = {}) => {
    options = { ...options, ...more }
    root.render(createElement(Page))
  }
  const draw = (more?: Partial<Options>) => act(async () => drawLater(more))
  let isOpen = true
  leave = () => {
    if (isOpen) act(() => root.unmount())
    isOpen = false
  }
  return { now, draw, drawLater, next, ready: draw() }
}
const text = (words: string): ChatEvent => ({ type: 'text', text: words })

test('an answer grows piece by piece, and the next question belongs to the same chat', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('How many?')))
  assert.deepEqual([now.chat.running, asks()[0]!.body.question], [true, 'How many?'])
  const step = { id: 1, tool: 'look' } as const
  await asks()[0]!.send(text('Let me'), text(' see'), { type: 'step', step })
  assert.deepEqual(now.chat.messages[0]!.parts, [text('Let me see'), { type: 'step', step, state: 'running' }])
  await asks()[0]!.send({ type: 'step-end', id: 1, failed: true }, text('\n\nTw'), text('elve 门'))
  assert.deepEqual(now.chat.messages[0]!.parts, [text('Let me see'), { type: 'step', step, state: 'failed' }, text('Twelve 门')])
  await act(async () => now.chat.send(written('Too early')))
  assert.deepEqual([asks().length, now.chat.messages.length], [1, 1])
  await asks()[0]!.send({ type: 'end' })
  assert.equal(now.chat.messages[0]!.state, 'done')
  await act(async () => now.chat.send(written('And now?')))
  assert.equal(asks()[1]!.body.chat, asks()[0]!.body.chat)
})

test('a question waits for a change that is on its way, and is then about the new version', async () => {
  const { now, draw, ready } = open({ changing: true })
  await ready
  await act(async () => now.chat.send(written('How many?')))
  assert.deepEqual([now.chat.running, asks().length], [true, 0])
  await draw({ changing: false, about: { docId: 'two', layout: 'Model', selected: ['A1'] } })
  assert.equal(asks().length, 1)
  assert.match(asks()[0]!.url, /docs\/two\/ask/)
  assert.deepEqual(asks()[0]!.body.selected, ['A1'])
  // A change while the answer comes does not ask again.
  await draw({ changing: true })
  await draw({ changing: false })
  assert.equal(asks().length, 1)

  await act(async () => now.chat.stop())
  await draw({ changing: true })
  await act(async () => now.chat.send(written('And now?')))
  await act(async () => now.chat.stop())
  await draw({ changing: false })
  assert.equal(asks().length, 1, 'a question that was stopped while it waited is never sent')
})

test('Stop keeps the words that are there', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('How many?')))
  await asks()[0]!.send(text('Twelve'))
  await act(async () => now.chat.stop())
  assert.ok(asks()[0]!.signal!.aborted)
  assert.deepEqual([now.chat.messages[0]!.parts, now.chat.messages[0]!.state], [[text('Twelve')], 'stopped'])
  await act(async () => now.chat.send(written('Go on')))
  await asks()[1]!.send(text('Ok'), { type: 'end' })
  assert.deepEqual(now.chat.messages.map(({ state }) => state), ['stopped', 'done'])
})

test('a problem is shown, and the same question can be sent again', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('How many?')))
  await asks()[0]!.send(text('Tw'), { type: 'end', problem: { code: 'AI_LIMIT', message: 'Limit', resetsAt: 5 } })
  const [message] = now.chat.messages
  assert.deepEqual([message!.state, (message!.problem as { code: string }).code, message!.resetsAt], ['failed', 'AI_LIMIT', 5])
  await act(async () => now.chat.again(1))
  assert.equal(asks()[1]!.body.question, 'How many?')
  assert.deepEqual([now.chat.messages.length, now.chat.messages[0]!.parts, now.chat.messages[0]!.problem], [1, [], undefined])
  // The helper stopped, so the answer ends without its last line.
  await asks()[1]!.close()
  assert.equal(now.chat.messages[0]!.state, 'failed')
})

test('again asks about the same objects, but about the newest version', async () => {
  const about = { docId: 'one', layout: 'Model', selected: ['A1', 'A2'] }
  const { now, draw, ready } = open({ about })
  await ready
  const fail = async () => asks().at(-1)!.send({ type: 'end', problem: { code: 'AI_LIMIT', message: 'Limit' } })
  await act(async () => now.chat.send(written('How long?')))
  await fail()
  await draw({ about: { ...about, layout: 'A1', selected: [] } })
  await act(async () => now.chat.again(1))
  assert.deepEqual([asks()[1]!.body.selected, asks()[1]!.body.layout], [['A1', 'A2'], 'Model'])
  await fail()
  await draw({ about: { docId: 'two', layout: 'Model', selected: ['B1'] } })
  await act(async () => now.chat.again(1))
  assert.match(asks()[2]!.url, /docs\/two\/ask/)
  assert.deepEqual(asks()[2]!.body.selected, ['B1'])
  await fail()
  await draw({ about: { docId: 'three', layout: 'Model', selected: ['C1'], isPointed: true } })
  await act(async () => now.chat.again(1))
  assert.deepEqual(asks()[3]!.body.selected, [], 'what an answer showed is not what it was about')
  await fail()
  await act(async () => now.chat.send(written('And these?')))
  assert.deepEqual(asks()[4]!.body.selected, ['C1'], 'but a new question can be about it')
})

test('the helper hears when nobody looks, and when the chat ends', async () => {
  const { now, draw, ready } = open()
  await ready
  await draw({ shown: false })
  assert.deepEqual(others(), [])
  await act(async () => now.chat.startNew())
  assert.deepEqual(others(), [], 'a chat without a question is not known to the helper')
  await act(async () => now.chat.send(written('How many?')))
  assert.deepEqual(others(), [], 'the answer goes on')
  await asks()[0]!.send({ type: 'end' })
  assert.deepEqual(others(), ['POST /api/chats/ID/rest'])
  await act(async () => now.chat.startNew())
  assert.deepEqual([now.chat.messages.length, others().at(-1)], [0, 'DELETE /api/chats/ID'])
  await act(async () => now.chat.send(written('New')))
  assert.notEqual(asks()[1]!.body.chat, asks()[0]!.body.chat)
  leave()
  assert.ok(asks()[1]!.signal!.aborted)
  assert.equal(others().filter((url) => url.startsWith('DELETE')).length, 2)
})

test('files go with their question, also when it is sent again, and an empty line changes nothing', async () => {
  const { now, ready } = open()
  await ready
  const file = { id: 'x', name: 'a.csv', type: 'text/plain' as const, data: 'a,b', size: 3 }
  await act(async () => now.chat.send(written('What is this?', [file])))
  const sent = [{ name: 'a.csv', type: 'text/plain', data: 'a,b' }]
  assert.deepEqual(asks()[0]!.body.files, sent)
  await asks()[0]!.sendRaw('\n\n')
  assert.equal(now.chat.messages[0]!.state, 'running')
  await asks()[0]!.send({ type: 'end', problem: { code: 'AI_FAILED', message: '' } })
  await act(async () => now.chat.again(1))
  assert.deepEqual(asks()[1]!.body.files, sent)
})

test('a question goes where the person agreed to when they sent it, and every try counts for the cost', async () => {
  const { now, draw, ready } = open({ changing: true })
  await ready
  await act(async () => now.chat.send(written('How many?')))
  await draw({ service: 'ai.example.com' })
  await draw({ changing: false })
  assert.equal(asks()[0]!.body.service, 'Anthropic')
  await asks()[0]!.send({ type: 'end', cost: 0.5, problem: { code: 'AI_OTHER_SERVICE', message: '' } })
  await act(async () => now.chat.again(1))
  assert.equal(asks()[1]!.body.service, 'ai.example.com', 'again is a new yes')
  await asks()[1]!.send({ type: 'end', cost: 0.25 })
  assert.deepEqual([now.chat.messages[0]!.cost, costOf(now.chat.messages)], [0.25, 0.75])
})

/** Three questions with an answer, each for a dollar. */
async function askThree() {
  const page = open()
  await page.ready
  for (const [i, question] of ['One', 'Two', 'Three'].entries()) {
    await act(async () => page.now.chat.send(written(question)))
    await asks()[i]!.send(text(`Answer ${i}`), { type: 'end', cost: 1 })
  }
  return page
}
const questions = ({ messages }: ReturnType<typeof useChat>) => messages.map(({ question, state }) => `${question} ${state}`)
const failure = { type: 'end', cost: 0.5, problem: { code: 'AI_LIMIT', message: 'Limit' } } as const

test('an edited question takes the place of the old one and of everything after it, also for the AI', async () => {
  const { now } = await askThree()
  const [one, two, three] = asks().map(({ body }) => body.turn)
  assert.deepEqual(asks().map(({ body }) => body.after), [[], [one], [one, two]])
  await act(async () => now.chat.edit(2, written('New two')))
  assert.deepEqual(questions(now.chat), ['One done', 'New two running'])
  const { turn, after } = asks()[3]!.body
  assert.deepEqual(after, [one])
  assert.ok(![one, two, three].includes(turn))
  await act(async () => now.chat.edit(1, written('Too early')))
  assert.equal(now.chat.messages.length, 2, 'nothing goes back during an answer')
  await asks()[3]!.send(text('Yes'), { type: 'end', cost: 1 })
  assert.equal(costOf(now.chat.messages), 4, 'what is gone was paid too')
  await act(async () => now.chat.send(written('Go on')))
  assert.deepEqual(asks()[4]!.body.after, [one, turn])
  assert.equal(undone.length, 0)
})

test('the old messages come back when the edited question does not begin', async () => {
  const { now } = await askThree()
  const before = now.chat.messages
  const files = [{ id: 'x', name: 'a.csv', type: 'text/plain' as const, data: 'a,b', size: 3 }]
  await act(async () => now.chat.edit(2, written('New two', files)))
  await asks()[3]!.send({ type: 'text', text: '\n' }, failure)
  assert.deepEqual(now.chat.messages.map(({ turn }) => turn), before.map(({ turn }) => turn))
  assert.deepEqual([undone[0]!.text, undone[0]!.files, (undone[0]!.problem as { code: string }).code], ['New two', files, 'AI_LIMIT'])
  assert.equal(costOf(now.chat.messages), 3.5)
  // The helper does not answer at all.
  isDown = true
  await act(async () => now.chat.edit(1, written('New one')))
  assert.deepEqual([questions(now.chat).length, undone[1]!.text], [3, 'New one'])
  isDown = false
  await act(async () => now.chat.edit(1, written('New one')))
  await act(async () => now.chat.stop())
  assert.deepEqual([questions(now.chat), undone[2]!.text, undone[2]!.state], [['One done', 'Two done', 'Three done'], 'New one', 'stopped'])
  await act(async () => now.chat.send(written('Four')))
  assert.deepEqual(asks().at(-1)!.body.after, before.map(({ turn }) => turn))
})

test('once the edited question has an answer, the old messages stay away', async () => {
  const { now } = await askThree()
  await act(async () => now.chat.edit(2, written('New two')))
  await asks()[3]!.send(text('Yes'))
  assert.equal(now.chat.messages.at(-1)!.replaced, undefined)
  await act(async () => now.chat.stop())
  assert.deepEqual([questions(now.chat), undone.length], [['One done', 'New two stopped'], 0])
})

test('again on an earlier answer also goes back, and a stop that comes late does not touch the new try', async () => {
  const { now } = await askThree()
  await act(async () => now.chat.again(2))
  assert.deepEqual([questions(now.chat), asks()[3]!.body.question], [['One done', 'Two running'], 'Two'])
  await asks()[3]!.send(failure)
  assert.deepEqual([questions(now.chat).length, undone[0]!.isEdited], [3, undefined])
  await act(async () => {
    now.chat.again(3)
    now.chat.stop()
    now.chat.again(3)
  })
  await asks().at(-1)!.send(text('Yes'), { type: 'end' })
  assert.deepEqual([questions(now.chat), answerText(now.chat.messages[2]!.parts)], [['One done', 'Two done', 'Three done'], 'Yes'])
})

test('a failed answer keeps its words when the next try does not begin', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('One')))
  await asks()[0]!.send(text('Half'), { ...failure, problem: { code: 'AI_QUIET', message: '' } })
  await act(async () => now.chat.again(1))
  await asks()[1]!.send(failure)
  const [message] = now.chat.messages
  assert.deepEqual([message!.parts, message!.state, (message!.problem as { code: string }).code], [[text('Half')], 'failed', 'AI_LIMIT'])
  assert.deepEqual([costOf(now.chat.messages), message!.turn, undone.length], [1, asks()[0]!.body.turn, 0])
})

test('the page knows how the last answer ended, also when the old messages are back', async () => {
  const { now } = await askThree()
  assert.equal(now.chat.outcome, 'done')
  await act(async () => now.chat.edit(1, written('New one')))
  await asks()[3]!.send(failure)
  assert.deepEqual([now.chat.outcome, now.chat.messages.at(-1)!.state], ['failed', 'done'])
  await act(async () => now.chat.edit(1, written('New one')))
  await act(async () => now.chat.stop())
  assert.equal(now.chat.outcome, 'stopped')
})

test('an edited question is about the drawing as it is now', async () => {
  const about = { docId: 'one', layout: 'Model', selected: ['A1'] }
  const { now, draw, ready } = open({ about })
  await ready
  await act(async () => now.chat.send(written('How long?')))
  await asks()[0]!.send(text('Ten'), { type: 'end' })
  const edit = async (seen: Options['about']) => {
    await draw({ about: seen })
    await act(async () => now.chat.edit(1, written('How long is it?')))
    await asks().at(-1)!.send(text('Ten'), { type: 'end' })
    return [asks().at(-1)!.url.split('/').at(-2), asks().at(-1)!.body.layout, asks().at(-1)!.body.selected]
  }
  assert.deepEqual(await edit({ ...about, selected: [] }), ['one', 'Model', ['A1']], 'the objects it was about, when nothing else is selected')
  assert.deepEqual(await edit({ ...about, selected: ['B1'] }), ['one', 'Model', ['B1']])
  assert.deepEqual(await edit({ docId: 'two', layout: 'A1', selected: [] }), ['two', 'A1', []])
  assert.deepEqual(await edit({ docId: 'two', layout: 'A1', selected: ['C1'], isPointed: true }), ['two', 'A1', []], 'what an answer showed is not the choice of the person')
  assert.deepEqual(await edit({ ...about, selected: ['C1'], isPointed: true }), ['one', 'Model', []])
})

test('an answer is copied as Markdown without its steps, and has its time', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('How many?')))
  assert.equal(now.chat.messages[0]!.endedAt, undefined)
  await asks()[0]!.send(text('Let me see.'), { type: 'step', step: { id: 1, tool: 'look' } }, text('\n\n**12** doors\n'), { type: 'end' })
  const { parts, sentAt, endedAt } = now.chat.messages[0]!
  assert.equal(answerText(parts), 'Let me see.\n\n**12** doors')
  assert.ok(endedAt! >= sentAt)
})

test('a question can be tried again and edited later, so it keeps the whole of its files', async () => {
  const { now, ready } = open()
  await ready
  const file = { id: 'x', name: 'a.csv', type: 'text/plain' as const, data: 'a,b', size: 3 }
  await act(async () => now.chat.send(written('One', [file])))
  await asks()[0]!.send(text('Yes'), { type: 'end' })
  await act(async () => now.chat.send(written('Two')))
  await act(async () => now.chat.stop())
  await act(async () => now.chat.again(1))
  assert.deepEqual(asks()[2]!.body.files, [{ name: 'a.csv', type: 'text/plain', data: 'a,b' }])
})

test('older attachments past the 30 MB budget drop their data while keeping names and thumbnails, and empty data is never sent', async () => {
  const { now, ready } = open()
  await ready
  const mb = 1024 * 1024
  const thumb = 'data:image/jpeg;base64,thumb'
  const first = { id: '1', name: 'one.png', type: 'image/png' as const, data: 'one-data', size: 15 * mb, preview: thumb }
  const second = { id: '2', name: 'two.pdf', type: 'application/pdf' as const, data: 'two-data', size: 15 * mb }
  const third = { id: '3', name: 'three.pdf', type: 'application/pdf' as const, data: 'three-data', size: 15 * mb }

  await act(async () => now.chat.send(written('One', [first])))
  await asks()[0]!.send(text('A1'), { type: 'end' })
  await act(async () => now.chat.send(written('Two', [second])))
  await asks()[1]!.send(text('A2'), { type: 'end' })
  // Two 15 MB turns fit within the 30 MB budget.
  assert.equal(now.chat.messages[0]!.files[0]!.data, 'one-data')
  assert.equal(now.chat.messages[1]!.files[0]!.data, 'two-data')

  await act(async () => now.chat.send(written('Three', [third])))
  await asks()[2]!.send(text('A3'), { type: 'end' })
  // Turn 1 exceeded 30 MB: data cleared, name & thumbnail kept; Turns 2 and 3 keep data.
  assert.deepEqual(now.chat.messages[0]!.files[0], { ...first, data: '' })
  assert.equal(now.chat.messages[1]!.files[0]!.data, 'two-data')
  assert.equal(now.chat.messages[2]!.files[0]!.data, 'three-data')

  // Try again on an evicted turn does not silently send without files or with empty data.
  await act(async () => now.chat.again(1))
  assert.equal(asks().length, 3)

  // Recent turn within budget still resends its full payload.
  await act(async () => now.chat.again(2))
  assert.equal(asks().length, 4)
  assert.deepEqual(asks()[3]!.body.files, [{ name: 'two.pdf', type: 'application/pdf', data: 'two-data' }])
  await asks()[3]!.send(text('A2b'), { type: 'end' })

  // Defense in depth: even if edit receives an evicted file entry, api.ask never sends empty data.
  await act(async () => now.chat.edit(1, written('One edited', [{ ...first, data: '' }, second])))
  assert.equal(asks().length, 5)
  assert.deepEqual(asks()[4]!.body.files, [{ name: 'two.pdf', type: 'application/pdf', data: 'two-data' }])
})

test('a question that is sent again and does not begin clears no files of the others', async () => {
  const { now, ready } = open()
  await ready
  const file = (name: string) => ({ id: name, name, type: 'application/pdf' as const, data: name, size: 15 * 1024 * 1024 })
  for (const [i, files] of [[file('one')], [file('two')], []].entries()) {
    await act(async () => now.chat.send(written('Go', files)))
    await asks()[i]!.send(text('Yes'), { type: 'end' })
  }
  const kept = () => now.chat.messages.map(({ files }) => files.map(({ data }) => data).join())
  await act(async () => now.chat.edit(3, written('With a file', [file('three')])))
  await asks()[3]!.send(failure)
  assert.deepEqual(kept(), ['one', 'two', ''])
  await act(async () => now.chat.edit(3, written('With a file', [file('three')])))
  await asks()[4]!.send(text('Yes'))
  assert.deepEqual(kept(), ['', 'two', 'three'], 'once it has begun, the limit counts')
})

test('leaving the page ends the chat, also when the browser keeps the page for the Back button', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('How many?')))
  await act(async () => void window.dispatchEvent(new window.PageTransitionEvent('pagehide', { persisted: true })))
  assert.ok(asks()[0]!.signal!.aborted)
  assert.deepEqual([now.chat.messages[0]!.state, others()], ['stopped', ['DELETE /api/chats/ID']])
})

test('a question of the AI waits for the reply, and comes back when the reply did not arrive', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('Make a schedule')))
  const request = { id: 'one', kind: 'search' as const, words: 'door width' }
  await asks()[0]!.send({ type: 'request', request })
  assert.deepEqual(now.chat.request, request)
  isDown = true
  await act(async () => assert.rejects(now.chat.reply('one', { permission: 'once' })))
  assert.deepEqual(now.chat.request, request)
  isDown = false
  await act(async () => void (await now.chat.reply('one', { permission: 'once' })))
  assert.equal(now.chat.request, undefined)
  assert.deepEqual(calls.at(-1)?.body, { permission: 'once' })
  await asks()[0]!.send({ type: 'request', request: { ...request, id: 'two' } }, { type: 'request', request: { ...request, id: 'three' } })
  assert.deepEqual(now.chat.request, { ...request, id: 'two' })
  await asks()[0]!.send({ type: 'request-end', id: 'two' })
  assert.deepEqual(now.chat.request, { ...request, id: 'three' }, 'the AI does not wait for the second one any more')
  await act(async () => now.chat.stop())
  assert.equal(now.chat.request, undefined, 'nobody waits after a stop')
})

test('a place that the AI shows is followed once, and stays with the answer', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('Where is the door?')))
  const place: Shown = { docId: 'one', layout: 'Model', box: [0, 0, 5, 5], handles: ['A1'], count: 1 }
  const step = { id: 1, tool: 'show', title: 'The door' } as const
  await asks()[0]!.send({ type: 'step', step })
  assert.deepEqual(followed, [])
  await asks()[0]!.send({ type: 'step-end', id: 1, failed: false, shown: place })
  assert.deepEqual(followed, [{ place, turn: asks()[0]!.body.turn }])
  assert.deepEqual(started, [asks()[0]!.body.turn])
  assert.deepEqual(now.chat.messages[0]!.parts, [{ type: 'step', step, state: 'done', shown: place }])
  await act(async () => now.chat.stop())
  // Try again that does not begin brings the old answer back, with its place.
  await act(async () => now.chat.again(1))
  await asks()[1]!.send({ type: 'end', problem: { code: 'AI_LIMIT', message: 'x' } })
  assert.deepEqual(now.chat.messages[0]!.parts.at(-1), { type: 'step', step, state: 'done', shown: place })
  assert.equal(followed.length, 1)
})

test('nothing is followed after a stop, also when it had already arrived', async () => {
  const places: Shown[] = []
  const { now, ready } = open({ onFollow: (place) => {
    places.push(place)
    now.chat.stop()
  } })
  await ready
  await act(async () => now.chat.send(written('Where are the doors?')))
  const end: ChatEvent = { type: 'step-end', id: 1, failed: false, shown: { docId: 'one', layout: 'Model', box: [0, 0, 5, 5], handles: ['A1'] } }
  await asks()[0]!.send(end, end)
  assert.equal(places.length, 1)
})

test('an answer that ends just after its last news is not asked for again', async () => {
  const { now, draw, ready } = open()
  await ready
  await act(async () => now.chat.send(written('Draw a room')))
  // As in a browser: the page is drawn in its own time, and what a render has to do later can come after the end.
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: false })
  const { sendLater } = asks()[0]!
  for (let i = 1; i <= 40; i++) await sendLater({ type: 'step', step: { id: i, tool: 'look' } })
  await sendLater({ type: 'end' })
  await new Promise((resolve) => setTimeout(resolve, 30))
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true })
  await draw()
  assert.equal(now.chat.messages[0]?.state, 'done')
  assert.equal(asks().length, 1)
})

test('what the AI draws goes to the drawing, and the end of the answer and of the chat too', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('Draw a room')))
  const { chat } = asks()[0]!.body as { chat: string }
  const from = { chat, docId: 'one' }
  const event: ChatEvent = { type: 'draw', draft: 'd', steps: [{ n: 1, layer: '0', shape: { type: 'line', from: [0, 0], to: [1, 0] } }] }
  await asks()[0]!.send({ type: 'step', step: { id: 1, tool: 'draw', title: 'Room' } }, event, { type: 'step-end', id: 1, failed: false, drawn: { steps: 1, refused: 0 } }, { type: 'draft', draft: 'd', steps: 1 })
  assert.deepEqual(drafted, [{ type: 'gone' }, { type: 'begin', ...from, title: 'Room' }, { type: 'steps', ...from, event }])
  assert.deepEqual(now.chat.messages[0]!.parts, [{ type: 'step', step: { id: 1, tool: 'draw', title: 'Room' }, state: 'done', drawn: { steps: 1, refused: 0 } }])
  await act(async () => now.chat.stop())
  assert.deepEqual(drafted.slice(3), [{ type: 'over', isStopped: true }])
  await act(async () => now.chat.startNew())
  assert.deepEqual(drafted.slice(4), [{ type: 'gone' }])
})

test('a stop or a new chat that comes just before the question goes out counts', async () => {
  const { now, drawLater, next, ready } = open({ changing: true })
  await ready
  await act(async () => now.chat.send(written('How many?')))
  // As in a browser: the effects of a render can come later than a click after it.
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: false })
  const settled = () => new Promise((resolve) => setTimeout(resolve, 30))
  try {
    next.gap = () => now.chat.stop()
    drawLater({ changing: false })
    await settled()
    assert.equal(asks().length, 0, 'stopped')
    now.chat.send(written('And now?'))
    await settled()
    next.gap = () => now.chat.startNew()
    await asks()[0]!.sendLater(text('Twelve'))
    await settled()
    assert.equal(asks().length, 1, 'a new chat')
  } finally {
    Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true })
  }
})

test('a queued question keeps the search permission, model and effort chosen at Send', async () => {
  const { now, draw, ready } = open({ changing: true, search: false, model: 'a', effort: 'low' })
  await ready
  await act(async () => now.chat.send(written('How many?')))
  await draw({ search: true, model: 'b', effort: 'high', service: 'other.example.com' })
  await draw({ changing: false })
  const { service, search, model, effort } = asks()[0]!.body
  assert.equal(service, 'Anthropic')
  assert.deepEqual([search, model, effort], [false, 'a', 'low'])
  await asks()[0]!.send({ type: 'end' })
  await act(async () => now.chat.send(written('What else?')))
  assert.equal(asks()[1]!.body.search, true)
  assert.equal(asks()[1]!.body.service, 'other.example.com')
})

test('Send, Try again and Edit are blocked without an agreed service', async () => {
  const { now, draw, ready } = open({ service: undefined })
  await ready
  await act(async () => now.chat.send(written('How many?')))
  assert.equal(asks().length, 0)
  await draw({ service: 'Anthropic' })
  await act(async () => now.chat.send(written('How many?')))
  await asks()[0]!.send({ type: 'end', problem: { code: 'AI_OTHER_SERVICE', message: 'Changed' } })
  await draw({ service: undefined })
  await act(async () => now.chat.again(1))
  assert.equal(asks().length, 1)
  await act(async () => now.chat.edit(1, written('Changed')))
  assert.equal(asks().length, 1)
})

test('an edited or retried question keeps its files and permissions while it waits', async () => {
  const { now, draw, ready } = open()
  await ready
  await act(async () => now.chat.send(written('First')))
  await asks()[0]!.send(text('Ok'), { type: 'end' })
  const file = { id: 'x', name: 'a.csv', type: 'text/plain' as const, data: 'a,b', size: 3 }
  for (const edit of [true, false]) {
    await draw({ changing: true, service: 'Anthropic', search: false, model: 'a', effort: 'low' })
    await act(async () => edit ? now.chat.edit(1, written('Read', [file])) : now.chat.again(1))
    await draw({ changing: false, service: 'other.example.com', search: true, model: 'b', effort: 'high' })
    const call = asks().at(-1)!
    const { service, search, model, effort, files } = call.body
    assert.deepEqual([service, search, model, effort], ['Anthropic', false, 'a', 'low'])
    assert.deepEqual(files, [{ name: 'a.csv', type: 'text/plain', data: 'a,b' }])
    await call.send(text('Ok'), { type: 'end' })
  }
})

test('the stream confirms an accepted reply even when the POST response is lost', async (t) => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('Find a size')))
  const request = { id: 'one', kind: 'search' as const, words: 'door width' }
  const reply = { permission: 'always' as const }
  await asks()[0]!.send({ type: 'request', request })
  let disconnect!: () => void
  t.mock.method(globalThis, 'fetch', () => new Promise<Response>((_, reject) => {
    disconnect = () => reject(new Error('Disconnected'))
  }))
  let sent!: Promise<void>
  await act(async () => { sent = now.chat.reply(request.id, reply) })
  const accepted = { type: 'request-end' as const, id: request.id, reply }
  await asks()[0]!.send(accepted, { type: 'end' })
  await act(async () => {
    disconnect()
    await sent
  })
  assert.deepEqual(now.chat.messages[0]!.parts[0], { type: 'request', request, ended: true, reply })
})

test('a delayed No cannot be overtaken by Always for another pending search', async (t) => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('Find sizes')))
  const first = { id: 'one', kind: 'search' as const, words: 'door width' }
  const next = { ...first, id: 'two', words: 'wall height' }
  await asks()[0]!.send({ type: 'request', request: first }, { type: 'request', request: next })
  let finish!: () => void
  t.mock.method(globalThis, 'fetch', () => new Promise<Response>((resolve) => {
    finish = () => resolve(Response.json({ ok: true }))
  }))
  let sent!: Promise<void>
  await act(async () => { sent = now.chat.reply(first.id, { permission: 'no' }) })
  assert.deepEqual(now.chat.request, first)
  await act(async () => {
    finish()
    await sent
  })
  assert.deepEqual(now.chat.request, next)
})

test('a failed reply leaves the same interview open while another waits', async (t) => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send(written('Plan rooms')))
  const first = { id: 'one', kind: 'questions' as const, questions: [{ question: 'Which room?', several: false, choices: [] }] }
  await asks()[0]!.send({ type: 'request', request: first }, { type: 'request', request: { ...first, id: 'two' } })
  let disconnect!: () => void
  t.mock.method(globalThis, 'fetch', () => new Promise<Response>((_, reject) => {
    disconnect = () => reject(new Error('Disconnected'))
  }))
  let sent!: Promise<void>
  await act(async () => { sent = now.chat.reply(first.id, { answers: [['Kitchen']] }) })
  const during = now.chat.request
  await act(async () => {
    disconnect()
    await assert.rejects(sent)
  })
  assert.deepEqual(during, first)
  assert.deepEqual(now.chat.request, first)
})
