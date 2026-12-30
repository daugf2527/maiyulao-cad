import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { shift, type Matrix } from '../../../../shared/matrix.ts'
import type { Entity } from '../../../../shared/types.ts'
import type { View } from '../canvas/view.ts'
import { useSelectionCanvas } from './useSelectionCanvas.ts'

const line: Entity = {
  handle_hex: 'A1', etype: 'LINE', layer: '0', bbox: [10, 10, 60, 60], text: null, length: 1, area: 0,
  parts: [{ etype: 'LINE', layer: '0', bbox: [10, 10, 60, 60], points: [[10, 10], [60, 60]], closed: false }],
}
const entities = [line]
// The line is at the bottom left of the sheet, and the screen shows another part.
const view: View = { x: 5000, y: 5000, k: 1 }
const hidden = new Set<string>()
const sheet = { bbox: [0, 0, 10_000, 10_000] as [number, number, number, number], width: 10_000, height: 10_000 }

test('objects that move in from outside the screen are painted, and moving them on paints nothing again', () => {
  const page = new JSDOM('<div id="root"></div>', { pretendToBeVisual: true })
  Object.assign(globalThis, { window: page.window, document: page.window.document, getComputedStyle: page.window.getComputedStyle, IS_REACT_ACT_ENVIRONMENT: true })
  const { HTMLElement, HTMLCanvasElement } = page.window
  Object.defineProperties(HTMLElement.prototype, { clientWidth: { get: () => 800 }, clientHeight: { get: () => 600 } })
  let paints = 0
  let lines = 0
  const context = new Proxy({}, {
    get: (_, name) => () => {
      if (name === 'clearRect') [paints, lines] = [paints + 1, 0]
      if (name === 'moveTo') lines += 1
    },
    set: () => true,
  })
  HTMLCanvasElement.prototype.getContext = (() => context) as unknown as typeof HTMLCanvasElement.prototype.getContext
  function Page({ moveMatrix }: { moveMatrix?: Matrix }) {
    const { hostRef, canvasRef } = useSelectionCanvas({ entities, sheet, view, hidden, moveMatrix, gone: false })
    return createElement('div', { ref: hostRef }, createElement('canvas', { ref: canvasRef }))
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  const show = (moveMatrix?: Matrix) => act(() => root.render(createElement(Page, { moveMatrix })))
  show()
  assert.equal(lines, 0)
  show(shift([5400, 4700]))
  assert.equal(lines, 1)
  const before = paints
  for (let i = 1; i <= 20; i += 1) show(shift([5400 + i, 4700 + i]))
  assert.equal(paints, before)
  assert.equal(lines, 1)
  act(() => root.unmount())
  page.window.close()
})
