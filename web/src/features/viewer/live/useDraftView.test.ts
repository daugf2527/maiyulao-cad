import assert from 'node:assert/strict'
import { afterEach, beforeEach, mock, test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { Box } from '../../../../shared/types.ts'

const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement } = await import('react')
const { createRoot } = await import('react-dom/client')
const { useDraftView } = await import('./useDraftView.ts')

const small: Box = [0, 0, 1, 1]
const large: Box = [0, 0, 9, 9]
let went: Box[]
let moves: number
let share: number | null
let toDraft: () => void
let show: (props: { id?: string; box: Box | null; isDrawing?: boolean; isBusy?: boolean }) => void
let close: () => void
const wait = (ms: number) => act(() => mock.timers.tick(ms))

beforeEach(() => {
  mock.timers.enable({ apis: ['setTimeout', 'Date'] })
  mock.method(performance, 'now', () => Date.now())
  went = []
  moves = 0
  share = null
  const root = createRoot(window.document.getElementById('root')!)
  const Page = (props: Parameters<typeof show>[0]) => {
    toDraft = useDraftView({ isDrawing: true, isBusy: false, ...props, follow: (box) => void went.push(box), moves: () => moves, shareOf: () => share })
    return null
  }
  show = (props) => act(() => root.render(createElement(Page, props)))
  close = () => act(() => root.unmount())
})
afterEach(() => {
  close()
  mock.restoreAll()
  mock.timers.reset()
})

test('the view goes to the first steps, and again when they are no longer all in view', () => {
  show({ id: 'a', box: small })
  assert.deepEqual(went, [])
  wait(500)
  assert.deepEqual(went, [small])
  share = 0.5
  show({ id: 'a', box: large })
  wait(2000)
  assert.deepEqual(went, [small], 'it is in view')
  share = null
  show({ id: 'a', box: [0, 0, 20, 20] })
  wait(1000)
  assert.equal(went.length, 2)
})

test('steps that never stop do not hold the view back', () => {
  for (let i = 1; i <= 10; i++) {
    show({ id: 'a', box: [0, 0, i, i] })
    wait(100)
  }
  assert.equal(went.length, 1)
})

test('a place that is too small to see brings the view closer, but only at the start', () => {
  share = 0.01
  show({ id: 'a', box: small })
  wait(500)
  show({ id: 'a', box: large })
  wait(2000)
  assert.deepEqual(went, [small])
})

test('the view lets go when the person moves it, until they ask for the draft', () => {
  show({ id: 'a', box: small })
  moves = 1
  wait(500)
  show({ id: 'a', box: large })
  wait(2000)
  assert.deepEqual(went, [])
  act(() => toDraft())
  assert.deepEqual(went, [large])
  show({ id: 'a', box: [0, 0, 20, 20] })
  wait(2000)
  assert.equal(went.length, 2, 'and it follows again')
})

test('the view stays where it is while the person is in the middle of a command, and after it', () => {
  show({ id: 'a', box: small, isBusy: true })
  wait(3000)
  assert.deepEqual(went, [])
  show({ id: 'a', box: large })
  wait(3000)
  assert.deepEqual(went, [], 'what they measured stays in view after it')
})

test('the next draft has the view again', () => {
  moves = 3
  show({ id: 'a', box: small })
  moves = 4
  wait(500)
  show({ id: 'b', box: large })
  wait(500)
  assert.deepEqual(went, [large])
})
