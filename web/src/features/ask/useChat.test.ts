import assert from 'node:assert/strict'
import { afterEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { ChatEvent } from '../../../shared/chat.ts'

// React looks for these when it loads, so everything with React in it is loaded after them.
const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement, useLayoutEffect } = await import('react')
const { createRoot } = await import('react-dom/client')
const { useChat } = await import('./useChat.ts')

type Options = Parameters<typeof useChat>[0]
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

let leave = () => {}
afterEach(() => {
  leave()
  calls.length = 0
  isDown = false
})
function open(first: Partial<Options> = {}) {
  const now: { chat: ReturnType<typeof useChat> } = { chat: undefined! }
  let options: Options = { about: { docId: 'one', layout: 'Model', selected: [] }, service: 'Anthropic', changing: false, shown: true, ...first }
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
  await act(async () => now.chat.send('  How many? '))
  assert.deepEqual([now.chat.running, asks()[0]!.body.question], [true, 'How many?'])
  const step = { id: 1, tool: 'look' } as const
  await asks()[0]!.send(text('Let me'), text(' see'), { type: 'step', step })
  assert.deepEqual(now.chat.messages[0]!.parts, [text('Let me see'), { type: 'step', step, state: 'running' }])
  await asks()[0]!.send({ type: 'step-end', id: 1, failed: true }, text('\n\nTw'), text('elve 门'))
  assert.deepEqual(now.chat.messages[0]!.parts, [text('Let me see'), { type: 'step', step, state: 'failed' }, text('Twelve 门')])
  await act(async () => now.chat.send('Too early'))
  assert.deepEqual([asks().length, now.chat.messages.length], [1, 1])
  await asks()[0]!.send({ type: 'end' })
  assert.equal(now.chat.messages[0]!.state, 'done')
  await act(async () => now.chat.send('And now?'))
  assert.equal(asks()[1]!.body.chat, asks()[0]!.body.chat)
})

test('a question waits for a change that is on its way, and is then about the new version', async () => {
  const { now, draw, ready } = open({ changing: true })
  await ready
  await act(async () => now.chat.send('How many?'))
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
  await act(async () => now.chat.send('And now?'))
  await act(async () => now.chat.stop())
  await draw({ changing: false })
  assert.equal(asks().length, 1, 'a question that was stopped while it waited is never sent')
})

test('Stop keeps the words that are there', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send('How many?'))
  await asks()[0]!.send(text('Twelve'))
  await act(async () => now.chat.stop())
  assert.ok(asks()[0]!.signal!.aborted)
  assert.deepEqual([now.chat.messages[0]!.parts, now.chat.messages[0]!.state], [[text('Twelve')], 'stopped'])
  await act(async () => now.chat.send('Go on'))
  await asks()[1]!.send(text('Ok'), { type: 'end' })
  assert.deepEqual(now.chat.messages.map(({ state }) => state), ['stopped', 'done'])
})

test('a problem is shown, and the same question can be sent again', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send('How many?'))
  await asks()[0]!.send(text('Tw'), { type: 'end', problem: { code: 'AI_LIMIT', message: 'Limit', resetsAt: 5 } })
  const [message] = now.chat.messages
  assert.deepEqual([message!.state, (message!.problem as { code: string }).code, message!.resetsAt], ['failed', 'AI_LIMIT', 5])
  await act(async () => now.chat.again())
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
  await act(async () => now.chat.send('How long?'))
  await fail()
  await draw({ about: { ...about, layout: 'A1', selected: [] } })
  await act(async () => now.chat.again())
  assert.deepEqual([asks()[1]!.body.selected, asks()[1]!.body.layout], [['A1', 'A2'], 'Model'])
  await fail()
  await draw({ about: { docId: 'two', layout: 'Model', selected: ['B1'] } })
  await act(async () => now.chat.again())
  assert.match(asks()[2]!.url, /docs\/two\/ask/)
  assert.deepEqual(asks()[2]!.body.selected, ['B1'])
})

test('the helper hears when nobody looks, and when the chat ends', async () => {
  const { now, draw, ready } = open()
  await ready
  await draw({ shown: false })
  assert.deepEqual(others(), [])
  await act(async () => now.chat.startNew())
  assert.deepEqual(others(), [], 'a chat without a question is not known to the helper')
  await act(async () => now.chat.send('How many?'))
  assert.deepEqual(others(), [], 'the answer goes on')
  await asks()[0]!.send({ type: 'end' })
  assert.deepEqual(others(), ['POST /api/chats/ID/rest'])
  await act(async () => now.chat.startNew())
  assert.deepEqual([now.chat.messages.length, others().at(-1)], [0, 'DELETE /api/chats/ID'])
  await act(async () => now.chat.send('New'))
  assert.notEqual(asks()[1]!.body.chat, asks()[0]!.body.chat)
  leave()
  assert.ok(asks()[1]!.signal!.aborted)
  assert.equal(others().filter((url) => url.startsWith('DELETE')).length, 2)
})

test('files go with their question, also when it is sent again, and an empty line changes nothing', async () => {
  const { now, ready } = open()
  await ready
  const file = { id: 'x', name: 'a.csv', type: 'text/plain' as const, data: 'a,b', size: 3 }
  await act(async () => now.chat.send('What is this?', [file]))
  const sent = [{ name: 'a.csv', type: 'text/plain', data: 'a,b' }]
  assert.deepEqual(asks()[0]!.body.files, sent)
  await asks()[0]!.sendRaw('\n\n')
  assert.equal(now.chat.messages[0]!.state, 'running')
  await asks()[0]!.send({ type: 'end', problem: { code: 'AI_FAILED', message: '' } })
  await act(async () => now.chat.again())
  assert.deepEqual(asks()[1]!.body.files, sent)
})

test('a question goes where the person agreed to when they sent it, and every try counts for the cost', async () => {
  const { now, draw, ready } = open({ changing: true })
  await ready
  await act(async () => now.chat.send('How many?'))
  await draw({ service: 'ai.example.com' })
  await draw({ changing: false })
  assert.equal(asks()[0]!.body.service, 'Anthropic')
  await asks()[0]!.send({ type: 'end', cost: 0.5, problem: { code: 'AI_OTHER_SERVICE', message: '' } })
  await act(async () => now.chat.again())
  assert.equal(asks()[1]!.body.service, 'ai.example.com', 'again is a new yes')
  await asks()[1]!.send({ type: 'end', cost: 0.25 })
  assert.equal(now.chat.messages[0]!.cost, 0.75)
})

test('the whole file of a question is kept only while it can be sent again', async () => {
  const { now, ready } = open()
  await ready
  const file = { id: 'x', name: 'a.png', type: 'image/png' as const, data: 'AAAA', size: 3, preview: 'data:small' }
  const ask = (words: string) => act(async () => now.chat.send(words, [file]))
  const kept = () => now.chat.messages.map(({ files }) => files![0]!.data)
  await ask('done')
  await asks()[0]!.send({ type: 'end' })
  await ask('stopped')
  await act(async () => now.chat.stop())
  await ask('failed')
  await asks()[2]!.send({ type: 'end', problem: { code: 'AI_FAILED', message: '' } })
  assert.deepEqual(kept(), ['', '', 'AAAA'])
  await ask('next')
  assert.deepEqual(kept(), ['', '', '', 'AAAA'])
  assert.deepEqual(now.chat.messages[0]!.files, [{ ...file, data: '' }])
})

test('leaving the page ends the chat, also when the browser keeps the page for the Back button', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send('How many?'))
  await act(async () => void window.dispatchEvent(new window.PageTransitionEvent('pagehide', { persisted: true })))
  assert.ok(asks()[0]!.signal!.aborted)
  assert.deepEqual([now.chat.messages[0]!.state, others()], ['stopped', ['DELETE /api/chats/ID']])
})

test('a question of the AI waits for the reply, and comes back when the reply did not arrive', async () => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send('Make a schedule'))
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

test('an answer that ends just after its last news is not asked for again', async () => {
  const { now, draw, ready } = open()
  await ready
  await act(async () => now.chat.send('Draw a room'))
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

test('a stop or a new chat that comes just before the question goes out counts', async () => {
  const { now, drawLater, next, ready } = open({ changing: true })
  await ready
  await act(async () => now.chat.send('How many?'))
  // As in a browser: the effects of a render can come later than a click after it.
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: false })
  const settled = () => new Promise((resolve) => setTimeout(resolve, 30))
  try {
    next.gap = () => now.chat.stop()
    drawLater({ changing: false })
    await settled()
    assert.equal(asks().length, 0, 'stopped')
    now.chat.send('And now?')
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
  await act(async () => now.chat.send('How many?'))
  await draw({ search: true, model: 'b', effort: 'high', service: 'other.example.com' })
  await draw({ changing: false })
  const { service, search, model, effort } = asks()[0]!.body
  assert.equal(service, 'Anthropic')
  assert.deepEqual([search, model, effort], [false, 'a', 'low'])
  await asks()[0]!.send({ type: 'end' })
  await act(async () => now.chat.send('What else?'))
  assert.equal(asks()[1]!.body.search, true)
  assert.equal(asks()[1]!.body.service, 'other.example.com')
})

test('neither Send nor Try again works without an agreed service', async () => {
  const { now, draw, ready } = open({ service: undefined })
  await ready
  await act(async () => now.chat.send('How many?'))
  assert.equal(asks().length, 0)
  await draw({ service: 'Anthropic' })
  await act(async () => now.chat.send('How many?'))
  await asks()[0]!.send({ type: 'end', problem: { code: 'AI_OTHER_SERVICE', message: 'Changed' } })
  await draw({ service: undefined })
  await act(async () => now.chat.again())
  assert.equal(asks().length, 1)
})

test('the stream confirms an accepted reply even when the POST response is lost', async (t) => {
  const { now, ready } = open()
  await ready
  await act(async () => now.chat.send('Find a size'))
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
  await act(async () => now.chat.send('Find sizes'))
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
  await act(async () => now.chat.send('Plan rooms'))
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
