import assert from 'node:assert/strict'
import { test } from 'node:test'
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
// The line is at the bottom left of the sheet, and the screen shows another part: x 5000 to 5800 and y 4400 to 5000 of
// the drawing. Each of these changes puts the middle of the line at 5400, 4700, which is on screen.
const view: View = { x: 5000, y: 5000, k: 1 }
const hidden = new Set<string>()
const sheet = { bbox: [0, 0, 10_000, 10_000] as [number, number, number, number], width: 10_000, height: 10_000 }
const moves: Record<string, Matrix> = {
  move: shift([5365, 4665]),
  rotate: turn([385, 5050], 90),
  mirror: flip([[2717.5, 2367.5], [-1947.5, 7732.5]]),
}

type Counts = { paints: number; lines: number }

/** A page with the hook on it. Everything it changes outside the page is put back afterwards. */
function withPage(run: (show: (moveMatrix?: Matrix) => void, counts: Counts) => void) {
  const page = new JSDOM('<div id="root"></div>', { pretendToBeVisual: true })
  const keys = ['window', 'document', 'getComputedStyle', 'IS_REACT_ACT_ENVIRONMENT'] as const
  const saved = keys.map((key) => Object.getOwnPropertyDescriptor(globalThis, key))
  const { HTMLElement, HTMLCanvasElement } = page.window
  const getContext = HTMLCanvasElement.prototype.getContext
  const counts: Counts = { paints: 0, lines: 0 }
  const context = new Proxy({}, {
    get: (_, name) => () => {
      if (name === 'clearRect') [counts.paints, counts.lines] = [counts.paints + 1, 0]
      if (name === 'moveTo') counts.lines += 1
    },
    set: () => true,
  })
  Object.assign(globalThis, { window: page.window, document: page.window.document, getComputedStyle: page.window.getComputedStyle, IS_REACT_ACT_ENVIRONMENT: true })
  Object.defineProperties(HTMLElement.prototype, {
    clientWidth: { get: () => 800, configurable: true },
    clientHeight: { get: () => 600, configurable: true },
  })
  HTMLCanvasElement.prototype.getContext = (() => context) as unknown as typeof getContext
  const root = createRoot(page.window.document.querySelector('#root')!)
  try {
    function Page({ moveMatrix }: { moveMatrix?: Matrix }) {
      const { hostRef, canvasRef } = useSelectionCanvas({ entities, sheet, view, hidden, moveMatrix, gone: false })
      return createElement('div', { ref: hostRef }, createElement('canvas', { ref: canvasRef }))
    }
    run((moveMatrix) => act(() => root.render(createElement(Page, { moveMatrix }))), counts)
  } finally {
    act(() => root.unmount())
    HTMLCanvasElement.prototype.getContext = getContext
    Reflect.deleteProperty(HTMLElement.prototype, 'clientWidth')
    Reflect.deleteProperty(HTMLElement.prototype, 'clientHeight')
    keys.forEach((key, i) => {
      const descriptor = saved[i]
      if (descriptor) Object.defineProperty(globalThis, key, descriptor)
      else Reflect.deleteProperty(globalThis, key)
    })
    page.window.close()
  }
}

test('objects that move in from outside the screen are painted, and moving them on paints nothing again', () => {
  withPage((show, counts) => {
    show()
    assert.equal(counts.lines, 0)
    show(shift([5400, 4700]))
    assert.equal(counts.lines, 1)
    const before = counts.paints
    for (let i = 1; i <= 20; i += 1) show(shift([5400 + i, 4700 + i]))
    assert.equal(counts.paints, before)
    assert.equal(counts.lines, 1)
  })
})

for (const [name, move] of Object.entries(moves)) {
  test(`objects that ${name} in from outside the screen are painted`, () => {
    withPage((show, counts) => {
      show()
      assert.equal(counts.lines, 0)
      show(move)
      assert.equal(counts.lines, 1)
    })
  })
}

test('objects that a turn keeps outside the screen are not painted', () => {
  withPage((show, counts) => {
    // Half a turn about the line itself leaves it where it was, far from the screen.
    show(turn([35, 35], 180))
    assert.ok(counts.paints > 0)
    assert.equal(counts.lines, 0)
  })
})

test('the page puts back what it changed outside it', () => {
  const before = Object.getOwnPropertyDescriptor(globalThis, 'window')
  withPage(() => {})
  assert.deepEqual(Object.getOwnPropertyDescriptor(globalThis, 'window'), before)
  assert.equal('IS_REACT_ACT_ENVIRONMENT' in globalThis, false)
})
