import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { Box, Drawing } from '../../../../shared/types.ts'

// React looks for these when it loads, so everything with React in it is loaded after them.
const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
let resize: (width: number, height: number) => void
const calm = { matches: true }
Object.assign(window, { matchMedia: () => calm })
Object.assign(globalThis, {
  window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true, WheelEvent: window.WheelEvent, requestAnimationFrame: () => 0, cancelAnimationFrame: () => {},
  ResizeObserver: class {
    constructor(tell: (entries: unknown[]) => void) {
      resize = (width, height) => tell([{ contentRect: { width, height } }])
    }
    observe() {}
    disconnect() {}
  },
})
const { act, createElement } = await import('react')
const { createRoot } = await import('react-dom/client')
const { useViewport } = await import('./useViewport.ts')

const drawing = { bbox: [0, 0, 100, 100], width: 100, height: 100 } as Drawing
const place: Box = [70, 70, 90, 90]
let port: ReturnType<typeof useViewport>
let close: () => void
beforeEach(() => {
  const root = createRoot(window.document.getElementById('root')!)
  const Page = () => {
    port = useViewport(drawing)
    return createElement('div', { ref: port.rootRef, id: 'view' })
  }
  act(() => root.render(createElement(Page)))
  close = () => act(() => root.unmount())
})
afterEach(() => close())

const middle = () => {
  const { view, screen } = port
  return view && [view.x + screen.width / 2 / view.k, view.y + screen.height / 2 / view.k].map(Math.round)
}

test('every way in which the person moves the view is counted, and the AI is not', () => {
  act(() => resize(800, 600))
  const wheel = () => window.document.getElementById('view')!.dispatchEvent(new window.WheelEvent('wheel', { deltaY: -100 }))
  const ways = {
    wheel, pan: () => port.setView((view) => view && { ...view, x: view.x + 1 }), fit: () => port.fit(), zoomBy: () => port.zoomBy(2),
    zoomTo: () => port.zoomTo(2), zoomInto: () => port.zoomInto(place), focus: () => port.focus(place),
  }
  for (const [name, move] of Object.entries(ways)) {
    const before = port.moves()
    act(() => void move())
    assert.equal(port.moves(), before + 1, name)
  }
  const before = port.moves()
  act(() => port.fit())
  act(() => port.follow(place))
  assert.deepEqual([port.moves(), middle()], [before + 1, [80, 20]])
  // A panel that opens is not a move of the person.
  act(() => resize(500, 600))
  assert.equal(port.moves(), before + 1)
})

test('a place that comes before the sheet has a size is where it starts', () => {
  act(() => port.follow(place))
  act(() => resize(800, 600))
  assert.deepEqual(middle(), [80, 20])
})

test('a place is in view only when the bars at the bottom do not cover it', () => {
  assert.equal(port.shareOf(place), null, 'before the page has a size')
  act(() => resize(800, 600))
  act(() => port.follow(place))
  assert.ok(port.shareOf(place)! > 0)
  assert.equal(port.shareOf([0, 0, 10, 10]), null)
  const { view, screen } = port
  // A place that ends just above the lower edge of the screen.
  const low = 100 - (view!.y + (screen.height - 30) / view!.k)
  assert.equal(port.shareOf([75, low, 80, low + 5]), null)
})
