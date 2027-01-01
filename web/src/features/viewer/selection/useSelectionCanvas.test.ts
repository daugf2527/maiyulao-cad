import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { flip, shift, turn, type Matrix } from '../../../../shared/matrix.ts'
import type { Entity } from '../../../../shared/types.ts'
import type { View } from '../canvas/view.ts'
import { useSelectionCanvas } from './useSelectionCanvas.ts'

const line: Entity = {
  handle_hex: 'A1', etype: 'LINE', layer: '0', bbox: [10, 10, 60, 60], text: null, length: 1, area: 0,
  parts: [{ etype: 'LINE', layer: '0', bbox: [10, 10, 60, 60], points: [[10, 10], [60, 60]], closed: false }],
}
const entities = [line]
// The line is at the bottom left of the sheet, and the screen shows another part: x 5000 to 5800, y 4400 to 5000.
const view: View = { x: 5000, y: 5000, k: 1 }
const hidden = new Set<string>()
const sheet = { bbox: [0, 0, 10_000, 10_000] as [number, number, number, number], width: 10_000, height: 10_000 }

const GLOBALS = ['window', 'document', 'getComputedStyle', 'IS_REACT_ACT_ENVIRONMENT'] as const

/**
 * Mounts the hook on a page of its own and counts what it paints. Everything it changes on `globalThis` is put back
 * when the test ends, so the test does not leak into others that run in the same process.
 */
function mount(t: TestContext) {
  const saved = GLOBALS.map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const)
  const page = new JSDOM('<div id="root"></div>', { pretendToBeVisual: true })
  Object.assign(globalThis, { window: page.window, document: page.window.document, getComputedStyle: page.window.getComputedStyle, IS_REACT_ACT_ENVIRONMENT: true })
  // Only this page's own classes are changed, and they go away with the page.
  const { HTMLElement, HTMLCanvasElement } = page.window
  Object.defineProperties(HTMLElement.prototype, { clientWidth: { configurable: true, get: () => 800 }, clientHeight: { configurable: true, get: () => 600 } })
  const count = { paints: 0, lines: 0 }
  const context = new Proxy({}, {
    get: (_, name) => () => {
      if (name === 'clearRect') [count.paints, count.lines] = [count.paints + 1, 0]
      if (name === 'moveTo') count.lines += 1
    },
    set: () => true,
  })
  HTMLCanvasElement.prototype.getContext = (() => context) as unknown as typeof HTMLCanvasElement.prototype.getContext
  function Page({ moveMatrix }: { moveMatrix?: Matrix }) {
    const { hostRef, canvasRef } = useSelectionCanvas({ entities, sheet, view, hidden, moveMatrix, gone: false })
    return createElement('div', { ref: hostRef }, createElement('canvas', { ref: canvasRef }))
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  t.after(() => {
    act(() => root.unmount())
    page.window.close()
    for (const [name, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor)
      else delete (globalThis as Record<string, unknown>)[name]
    }
  })
  const show = (moveMatrix?: Matrix) => act(() => root.render(createElement(Page, { moveMatrix })))
  return { count, show }
}

test('objects that move in from outside the screen are painted, and moving them on paints nothing again', (t) => {
  const { count, show } = mount(t)
  show()
  assert.equal(count.lines, 0)
  show(shift([5400, 4700]))
  assert.equal(count.lines, 1)
  const before = count.paints
  for (let i = 1; i <= 20; i += 1) show(shift([5400 + i, 4700 + i]))
  assert.equal(count.paints, before)
  assert.equal(count.lines, 1)
})

test('objects that are turned or mirrored in from outside the screen are painted', async (t) => {
  // Each change takes the middle of the line, (35, 35), to about (5400, 4700), which is on the screen.
  const middle = [35, 35] as const
  const target = [5400, 4700] as const
  const across: [number, number] = [(middle[0] + target[0]) / 2, (middle[1] + target[1]) / 2]
  const changes: [string, Matrix][] = [
    ['a quarter turn about a far point', turn([385, 5050], 90)],
    ['a half turn', turn(across, 180)],
    ['a mirror', flip([across, [across[0] - (target[1] - middle[1]), across[1] + (target[0] - middle[0])]])],
  ]
  for (const [name, change] of changes) {
    await t.test(name, (t) => {
      const { count, show } = mount(t)
      show()
      assert.equal(count.lines, 0)
      show(change)
      assert.equal(count.lines, 1)
    })
  }
})

test('the test puts back what it changed on globalThis', () => {
  // Runs after the tests above in the same file, so it sees what they left behind.
  for (const name of GLOBALS) assert.equal(Object.hasOwn(globalThis, name), false, name)
})
