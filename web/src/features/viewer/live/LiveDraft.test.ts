import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { LiveStep } from '../../../lib/types.ts'

const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, {
  window,
  document: window.document,
  HTMLElement: window.HTMLElement,
  Node: window.Node,
  IS_REACT_ACT_ENVIRONMENT: true,
  requestAnimationFrame: () => 0,
  cancelAnimationFrame: () => {},
})
window.matchMedia = (() => ({ matches: true, addEventListener() {}, removeEventListener() {} })) as never

const React = await import('react')
const { act, createElement, useState } = React
Object.assign(globalThis, { React })
const { createRoot } = await import('react-dom/client')
const liveDraftFile: string = './LiveDraft.tsx'
const { LiveDraft } = await import(liveDraftFile)

const sheet = { width: 1000, height: 1000, bbox: [0, 0, 100, 100] as [number, number, number, number] }
const view = { x: 0, y: 0, k: 1 }
const steps: LiveStep[] = [
  { n: 1, layer: 'Wall', shape: { type: 'hatch', points: [[0, 0], [10, 0], [10, 10], [0, 10]], bulges: [0, 0, 0, 0], holes: [], hole_bulges: [], pattern: 'SOLID' } },
  { n: 2, layer: 'Wall', shape: { type: 'line', from: [0, 5], to: [10, 5] } },
]

test('LiveDraft portals hatches before .drawing while keeping non-hatch shapes above .drawing', () => {
  const seen: [string, number][] = []
  function Scene({ show }: { show: boolean }) {
    const [under, setUnder] = useState<HTMLDivElement | null>(null)
    return createElement(
      'div',
      null,
      createElement('div', { ref: setUnder, 'data-draft-back': '' }),
      createElement('div', { className: 'drawing' }),
      show && createElement(LiveDraft, { id: 'd1', steps, isDrawing: false, sheet, view, dimStyles: [], under, onSeen: (id: string, last: number) => seen.push([id, last]) }),
    )
  }
  const container = window.document.getElementById('root')!
  const root = createRoot(container)
  try {
    act(() => root.render(createElement(Scene, { show: true })))
    assert.deepEqual(seen.at(-1), ['d1', 2], 'the page knows what the person can see')
    const back = container.querySelector('[data-draft-back]')!
    const drawing = container.querySelector('.drawing')!
    const hatches = back.querySelector('[data-draft-hatches]')!
    const foreground = container.querySelector('[data-draft]')!

    assert.ok(hatches, 'hatch SVG portaled into back host')
    assert.equal(hatches.getAttribute('data-draft-hatches'), '1')
    assert.ok(hatches.querySelector('path'), 'hatch geometry rendered in back host')
    assert.equal(Boolean(hatches.compareDocumentPosition(drawing) & window.Node.DOCUMENT_POSITION_FOLLOWING), true, 'hatches precede .drawing')

    assert.equal(foreground.getAttribute('data-draft'), '2')
    assert.equal(Boolean(drawing.compareDocumentPosition(foreground) & window.Node.DOCUMENT_POSITION_FOLLOWING), true, 'non-hatch draft shapes follow .drawing')
    const fgGroup = foreground.querySelector(':scope > g')!
    assert.equal(fgGroup.children.length, 2, 'foreground group holds only the non-hatch line wrapper and pen stroke path')
    assert.equal(fgGroup.querySelectorAll(':scope > g path').length, 1, 'non-hatch line renders in foreground draft layer')
    assert.equal(fgGroup.querySelectorAll('path[fill]').length, 0, 'no hatch fill path renders in foreground draft layer')

    // Unmounting LiveDraft removes the portaled hatch SVG cleanly.
    act(() => root.render(createElement(Scene, { show: false })))
    assert.equal(back.querySelector('[data-draft-hatches]'), null)
  } finally {
    act(() => root.unmount())
  }
})
