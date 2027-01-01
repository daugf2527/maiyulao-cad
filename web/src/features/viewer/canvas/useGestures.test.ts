import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement, type PointerEvent } from 'react'
import { createRoot } from 'react-dom/client'
import { useGestures } from './useGestures.ts'
import type { View } from './view.ts'

const close = (a: number, b: number) => assert.ok(Math.abs(a - b) < 1e-6, `${a} is not ${b}`)

/** A page with two fingers on it, 200 pixels apart. `frame` is the browser's next picture. */
function touchPage() {
  const page = new JSDOM('<div id="root"></div>')
  let waiting: FrameRequestCallback[] = []
  const before = { raf: globalThis.requestAnimationFrame, cancel: globalThis.cancelAnimationFrame }
  Object.assign(globalThis, {
    window: page.window, document: page.window.document, IS_REACT_ACT_ENVIRONMENT: true,
    requestAnimationFrame: (run: FrameRequestCallback) => waiting.push(run),
    cancelAnimationFrame: () => { waiting = [] },
  })
  let view: View | null = { x: 0, y: 0, k: 1 }
  let updates = 0
  let gestures!: ReturnType<typeof useGestures>
  const nothing = () => {}
  function Page() {
    gestures = useGestures({
      selects: false, strokes: false, limits: [0.001, 1000], toWorld: (at) => at,
      setView: (next) => {
        updates += 1
        view = typeof next === 'function' ? next(view) : next
      },
      onFit: nothing, onMove: nothing, onClick: nothing, onWindow: nothing, onStroke: nothing, onStrokeEnd: nothing,
    })
    return null
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  act(() => root.render(createElement(Page)))
  const target = { getBoundingClientRect: () => ({ left: 0, top: 0 }), setPointerCapture: nothing }
  const event = (type: string, pointerId: number, clientX: number, clientY: number) =>
    ({ type, pointerId, clientX, clientY, currentTarget: target, pointerType: 'touch', button: 0, shiftKey: false, timeStamp: 0 }) as unknown as PointerEvent<HTMLDivElement>
  const { handlers } = gestures
  handlers.onPointerDown(event('pointerdown', 1, 300, 400))
  handlers.onPointerDown(event('pointerdown', 2, 500, 400))
  return {
    move: (finger: number, x: number, y = 400) => handlers.onPointerMove(event('pointermove', finger, x, y)),
    lift: (finger: number, x: number, y = 400) => act(() => handlers.onPointerUp(event('pointerup', finger, x, y))),
    down: (finger: number, x: number, y = 400) => handlers.onPointerDown(event('pointerdown', finger, x, y)),
    frame: () => {
      const now = waiting
      waiting = []
      for (const run of now) run(0)
    },
    view: () => view!,
    /** How many times the view was asked to change. */
    updates: () => updates,
    close: () => {
      act(() => root.unmount())
      page.window.close()
      Object.assign(globalThis, { requestAnimationFrame: before.raf, cancelAnimationFrame: before.cancel })
    },
  }
}

test('a pinch ends at the same zoom, however many moves come in one frame', () => {
  for (const perFrame of [1, 2, 3, 5, 7, 40]) {
    const page = touchPage()
    // One finger after the other, 50 pixels outward each: from 200 to 300 pixels apart.
    let moves = 0
    for (let i = 1; i <= 20; i += 1) {
      for (const move of [() => page.move(1, 300 - i * 2.5), () => page.move(2, 500 + i * 2.5)]) {
        move()
        moves += 1
        if (moves % perFrame === 0) page.frame()
        assert.ok(page.view().k > 0.99 && page.view().k < 1.51, `jumped to ${page.view().k} with ${perFrame} moves in a frame`)
      }
    }
    page.frame()
    close(page.view().k, 1.5)
    page.close()
  }
})

test('two fingers that move together move the drawing and do not zoom', () => {
  const page = touchPage()
  for (let i = 1; i <= 9; i += 1) {
    page.move(1, 300 + i * 10, 400 + i * 5)
    page.move(2, 500 + i * 10, 400 + i * 5)
    if (i % 3 === 0) page.frame()
  }
  page.frame()
  close(page.view().k, 1)
  close(page.view().x, -90)
  close(page.view().y, -45)
  page.close()
})

test('lifting a finger first shows its last move, and a third finger changes nothing', () => {
  const page = touchPage()
  page.down(3, 900)
  page.move(3, 100)
  page.frame()
  close(page.view().k, 1)
  page.move(1, 250)
  page.move(2, 550)
  page.lift(2, 550)
  close(page.view().k, 1.5)
  page.close()
})

test('a third finger that moves alone does not ask for a new view', () => {
  const page = touchPage()
  page.down(3, 900)
  for (let i = 1; i <= 6; i += 1) {
    page.move(3, 900 - i * 100)
    if (i % 2 === 0) page.frame()
  }
  page.frame()
  assert.equal(page.updates(), 0)
  page.move(1, 250)
  assert.equal(page.updates(), 1)
  page.close()
})

test('fingers that are back where they were by the next frame do not ask for a new view', () => {
  const page = touchPage()
  // The first move is shown at once; the rest come back to where the fingers were when it was shown.
  page.move(1, 250)
  assert.equal(page.updates(), 1)
  page.move(1, 200)
  page.move(2, 600)
  page.move(1, 250)
  page.move(2, 500)
  page.frame()
  assert.equal(page.updates(), 1)
  close(page.view().k, 1.25)
  // A move to another place still zooms from where the fingers were last shown.
  page.move(2, 550)
  page.frame()
  close(page.view().k, 1.5)
  page.close()
})

test('a finger that lands while a pinch waits for its frame does not change which two fingers zoom', () => {
  const page = touchPage()
  // The first move is shown at once; the second waits for the frame.
  page.move(1, 250)
  page.move(2, 550)
  page.down(3, 900)
  page.move(3, 100)
  page.frame()
  close(page.view().k, 1.5)
  // With the first finger lifted, the second and the third zoom: from 450 to 900 pixels apart.
  page.lift(1, 250)
  page.move(3, 1000)
  page.move(3, 1450)
  page.frame()
  close(page.view().k, 3)
  page.close()
})
