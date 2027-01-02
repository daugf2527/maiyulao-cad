import assert from 'node:assert/strict'
import { afterEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { AddAction, Doc } from '../../../shared/types.ts'
import type { DraftNews } from '../../lib/types.ts'

// React looks for these when it loads, so everything with React in it is loaded after them.
const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement } = await import('react')
const { createRoot } = await import('react-dom/client')
const { useLive } = await import('./useLive.ts')
const { I18nContext } = await import('../../i18n/useI18n.ts')
const { en } = await import('../../i18n/en.ts')

const calls: string[] = []
/** What the helper answers to the next Keep. */
let answer: () => Response | Promise<Response> = () => new Response('{}')
globalThis.fetch = (async (url: string, init: RequestInit) => {
  calls.push(`${init.method ?? 'GET'} ${url}${init.body ? ` ${String(init.body)}` : ''}`)
  return init.method === 'POST' ? answer() : new Response('{}')
}) as typeof fetch
const kept = (...steps: number[]) => () => new Response(JSON.stringify({ doc: { id: 'two', name: 'plan.dwg', bytes: 1 }, steps }))
const failed = (code: string) => () => new Response(JSON.stringify({ code, message: code }), { status: 422 })

type Options = Parameters<typeof useLive>[0]
let close = () => {}
afterEach(() => {
  close()
  calls.length = 0
})

function open(first: Partial<Options> = {}, { isSlow = false } = {}) {
  const now: { live: ReturnType<typeof useLive> } = { live: undefined! }
  const said: string[] = []
  const adopted: { doc: Doc; from: string; added: AddAction[] }[] = []
  const layers: string[] = []
  let stops = 0
  let options: Options = {
    docId: 'one', changing: false, settling: false, notify: (message) => said.push(message), onKept: (names) => layers.push(...names),
    adopt: (doc, from, added) => {
      adopted.push({ doc, from, added })
      // As on the page: the new version is on screen at once, and its picture comes later.
      show({ docId: doc.id, settling: true })
      return true
    },
    onStop: () => {
      stops += 1
      now.live.onNews({ type: 'over' })
    },
    ...first,
  }
  const root = createRoot(window.document.getElementById('root')!)
  const Page = () => {
    now.live = useLive(options)
    return null
  }
  const show = (more: Partial<Options>) => {
    options = { ...options, ...more }
    root.render(createElement(I18nContext, { value: { t: en } as never }, createElement(Page)))
  }
  const draw = (more: Partial<Options> = {}) => act(async () => show(more))
  close = () => act(() => root.unmount())
  const see = (last: number, id = 'd') => act(async () => now.live.onSeen(id, last))
  /** The pen is done at once, unless the test is about it. */
  const news = async (...all: DraftNews[]) => {
    await act(async () => all.forEach((one) => now.live.onNews(one)))
    if (!isSlow) await see(now.live.live?.steps.at(-1)?.n ?? 0)
  }
  return { now, draw, news, see, said, adopted, layers, stops: () => stops, run: (work: () => void) => act(async () => work()) }
}
const from = { chat: 'c', docId: 'one' }
const line = (n: number, layer = 'Wall') => ({ n, layer, shape: { type: 'line' as const, from: [0, n] as [number, number], to: [5, n] as [number, number] } })
const begin: DraftNews = { type: 'begin', ...from, title: 'Room' }
const steps = (...all: ReturnType<typeof line>[]): DraftNews => ({ type: 'steps', ...from, event: { type: 'draw', draft: 'd', steps: all } })
const gone = (n: number, problem?: { code: string; message: string }): DraftNews => ({ type: 'steps', ...from, event: { type: 'draw-gone', draft: 'd', steps: [n], problem } })
const over: DraftNews = { type: 'over' }

test('the person decides when the answer is over, and Keep is one version with everything in it', async () => {
  const { now, draw, news, run, adopted, layers, said } = open()
  await draw()
  assert.equal(now.live.whyNot, null)
  await news(begin)
  assert.deepEqual([now.live.live?.title, now.live.isWaiting, now.live.whyNot], ['Room', false, en.live.isDrawing])
  await news(steps(line(1)), steps(line(2, 'Door'), line(3)))
  // Not while the AI still draws.
  await run(now.live.keep)
  assert.deepEqual(calls, [])
  await news(over)
  assert.deepEqual([now.live.isWaiting, now.live.whyNot], [true, en.live.decideFirst])
  answer = kept(1, 2, 3)
  await run(now.live.keep)
  assert.deepEqual(calls, ['POST /api/chats/c/drafts/d {"doc":"one","last":3}'])
  assert.deepEqual(adopted.map(({ doc, from: at, added }) => [doc.id, at, added.map(({ layer, shapes }) => [layer, shapes.length])]), [['two', 'one', [['Wall', 2], ['Door', 1]]]])
  assert.deepEqual([layers, said, now.live.whyNot], [['Wall', 'Door'], [], null])
  // Its shapes stay until the new picture is there, and do not come back later.
  assert.equal(now.live.live?.steps.length, 3)
  await draw({ settling: false })
  assert.equal(now.live.live, null)
  await draw({ docId: 'one', settling: true })
  assert.equal(now.live.live, null)
})

test('Keep never takes more than the person saw: the first one shows the rest', async (t) => {
  let time = 0
  t.mock.method(performance, 'now', () => time)
  const { now, draw, news, see, run, said, adopted } = open({}, { isSlow: true })
  await draw()
  await news(begin, steps(line(1), line(2), line(3)), over)
  await see(1)
  await run(now.live.keep)
  assert.deepEqual([calls, said, now.live.isWaiting, now.live.live?.isStopped], [[], [en.live.lookFirst], true, true])
  // All of another draft is not all of this one.
  await see(3, 'other')
  await run(now.live.keep)
  assert.deepEqual(calls, [])
  await see(3)
  // A double click is one decision, made before the rest was on the page.
  time += 200
  await run(now.live.keep)
  assert.deepEqual([calls, now.live.isWaiting], [[], true])
  time += 600
  answer = kept(1, 2, 3)
  await run(now.live.keep)
  assert.deepEqual(calls, ['POST /api/chats/c/drafts/d {"doc":"one","last":3}'])
  assert.equal(adopted.length, 1)
})

test('a refused step is marked, one that was never meant goes, and nothing left is no draft', async () => {
  const { now, draw, news, run, said } = open()
  await draw()
  await news(begin, steps(line(1), line(2), line(3)), gone(2, { code: 'X', message: 'x' }), gone(3), over)
  assert.deepEqual(now.live.live?.steps.map(({ n, isRefused }) => [n, isRefused]), [[1, undefined], [2, true]])
  // The CLI refused one more while it was kept.
  answer = () => new Response(JSON.stringify({ doc: { id: 'two', name: 'plan.dwg', bytes: 1 }, steps: [] }))
  await run(now.live.keep)
  assert.deepEqual(said, [en.live.notKept(1)])
  await news({ type: 'gone' }, begin, steps(line(1)), gone(1, { code: 'X', message: 'x' }), over)
  assert.equal(now.live.live, null)
  await news(begin, over)
  assert.equal(now.live.live, null)
})

test('Escape stops first, and only the second one throws the draft away', async () => {
  const { now, draw, news, run, stops } = open()
  await draw()
  assert.equal(now.live.escape(), false)
  await news(begin, steps(line(1)))
  await run(now.live.escape)
  assert.deepEqual([stops(), now.live.isWaiting, now.live.armed], [1, true, true])
  await run(now.live.escape)
  assert.deepEqual([now.live.live, calls], [null, ['DELETE /api/chats/c/drafts/d']])
  // Without a stop before it, one press only warns.
  await news(begin, steps(line(1)), over)
  await run(now.live.escape)
  assert.deepEqual([now.live.isWaiting, now.live.armed], [true, true])
})

test('Keep waits until the drawing is the one that the draft is for', async () => {
  const { now, draw, news, run, said } = open()
  await draw()
  await news(begin, steps(line(1)), over)
  await draw({ docId: 'other' })
  assert.equal(now.live.isOld, true)
  await run(now.live.keep)
  await draw({ docId: 'one', changing: true })
  await run(now.live.keep)
  assert.deepEqual([said, calls], [[en.live.old, en.live.old], []])
  await draw({ changing: false })
  assert.deepEqual([now.live.isOld, now.live.isWaiting], [false, true])
})

test('after a problem the person can try again, unless the draft is gone', async () => {
  const { now, draw, news, run, said } = open()
  await draw()
  await news(begin, steps(line(1)), over)
  answer = failed('TIMEOUT')
  await run(now.live.keep)
  assert.equal(now.live.isWaiting, true)
  answer = failed('DRAFT_GONE')
  await run(now.live.keep)
  assert.deepEqual([now.live.live, said], [null, [en.errors.TIMEOUT, en.errors.DRAFT_GONE]])
})

test('leaving the page warns as long as nobody decided about the draft', async () => {
  const { now, draw, news, run } = open()
  const isWarned = () => !window.dispatchEvent(new window.Event('beforeunload', { cancelable: true }))
  await draw()
  assert.equal(isWarned(), false)
  await news(begin, steps(line(1)))
  assert.equal(isWarned(), true)
  await news(over)
  assert.equal(isWarned(), true)
  await run(now.live.undo)
  assert.equal(isWarned(), false)
})

test('a draft that this file can never take does not stay', async () => {
  const { now, draw, news, run, said } = open()
  await draw()
  await news(begin, steps(line(1)), over)
  answer = failed('EDIT_FILE')
  await run(now.live.keep)
  assert.deepEqual([now.live.live, said], [null, [en.errors.EDIT_FILE]])
})

test('while Keep is on its way, a question still has to wait', async () => {
  let arrive!: (answer: Response) => void
  answer = () => new Promise((resolve) => (arrive = resolve))
  const { now, draw, news, run } = open()
  await draw()
  await news(begin, steps(line(1)), over)
  assert.ok(now.live.isUndecided && now.live.isWaiting)
  await run(() => now.live.keep())
  assert.deepEqual([now.live.isUndecided, now.live.isWaiting, now.live.whyNot], [true, false, en.live.keeping])
  await act(async () => arrive(kept(1)()))
  assert.equal(now.live.isUndecided, false)
})

test('a chat that ends while the draft is kept adds nothing to the drawing', async () => {
  const { now, draw, news, run, adopted } = open()
  await draw()
  await news(begin, steps(line(1)), over)
  let send!: (answer: Response) => void
  answer = () => new Promise((resolve) => (send = resolve))
  await run(now.live.keep)
  assert.equal(now.live.live?.phase, 'keeping')
  await run(now.live.undo)
  assert.equal(now.live.live?.phase, 'keeping')
  await news({ type: 'gone' })
  await run(() => send(kept(1)()))
  assert.deepEqual([adopted, now.live.live, calls.at(-1)], [[], null, 'DELETE /api/docs/two'])
})

test('a draft is told of in the name of the program that draws it', async () => {
  const { now, draw, news } = open()
  await draw()
  await news({ ...begin, program: 'agy' } as DraftNews)
  assert.equal(now.live.live?.program, 'agy')
  assert.match(now.live.whyNot!, /Antigravity/)
})
