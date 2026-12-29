import assert from 'node:assert/strict'
import { register } from 'node:module'
import { test, type TestContext } from 'node:test'
import { JSDOM } from 'jsdom'

// Vite gives the page its pictures as addresses. Node needs to be told the same.
register(
  `data:text/javascript,${encodeURIComponent(
    'export async function load(url, context, next) { return /\\.(svg|png|css)(\\?.*)?$/.test(url) ? { format: "module", source: `export default ${JSON.stringify(url)}`, shortCircuit: true } : next(url, context) }',
  )}`,
)

// React looks for these when it loads, so everything with React in it is loaded after them.
const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, {
  window, document: window.document, localStorage: window.localStorage, IS_REACT_ACT_ENVIRONMENT: true,
  ResizeObserver: class { observe() {} disconnect() {} unobserve() {} },
  HTMLElement: window.HTMLElement, Element: window.Element, Node: window.Node, DOMParser: window.DOMParser,
  // The page's listeners only accept signals from the page's own window.
  AbortController: window.AbortController, AbortSignal: window.AbortSignal,
  requestAnimationFrame: () => 0, cancelAnimationFrame: () => {},
})
window.HTMLDialogElement.prototype.showModal = () => {}
window.HTMLDialogElement.prototype.close = () => {}
window.matchMedia = (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never
const React = await import('react')
const { act, createElement } = React
// The test runner compiles JSX to the old form, which expects React by name.
Object.assign(globalThis, { React })
const { createRoot } = await import('react-dom/client')
const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
// Named in a variable, so the type check of the tests does not follow it into the page's own JSX and pictures.
const pageFile: string = './App.tsx'
const { default: App } = await import(pageFile)
const { I18nContext } = await import('./i18n/useI18n.ts')
const { en } = await import('./i18n/en.ts')
const { formatFor } = await import('./lib/format.ts')

const settle = () => new Promise((done) => setTimeout(done, 10))
const mockSvg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100"><path d="M0 0L100 100" stroke="#ffffff"/></svg>'
const flush = async () => {
  for (let i = 0; i < 6; i += 1) await act(async () => { await settle() })
}
/** The whole page, with a server that the test answers for. */
async function page(t: TestContext) {
  const client = new QueryClient()
  const root = createRoot(window.document.getElementById('root')!)
  t.after(() => {
    act(() => root.unmount())
    client.clear()
  })
  await act(async () => root.render(createElement(QueryClientProvider, { client }, createElement(I18nContext, { value: { t: en, fmt: formatFor(en), language: 'en' } as never }, createElement(App)))))
}

test('a drawing that is not opened after all also stops its picture', async (t) => {
  const inspections: (() => void)[] = []
  const renders = new Map<string, AbortSignal>()
  let opened = 0
  t.mock.method(globalThis, 'fetch', (url: string, init: RequestInit) => {
    const id = url.split('/')[3]!
    if (url.startsWith('/api/docs?')) return Promise.resolve(Response.json({ id: `doc${++opened}`, name: 'plan.dwg', bytes: 1 }))
    if (url.includes('/inspect')) return new Promise((resolve) => inspections.push(() => resolve(Response.json({ inspect: { active_layout: 'Model' } }))))
    if (url.includes('/drawing.svg?')) renders.set(id, init.signal!)
    return new Promise(() => {})
  })
  await page(t)
  const choose = () => act(async () => {
    const input = window.document.querySelector('input[type=file]')!
    Object.defineProperty(input, 'files', { configurable: true, value: [new File(['x'], 'plan.dwg')] })
    input.dispatchEvent(new window.Event('change', { bubbles: true }))
    await settle()
  })
  await choose()
  await choose()
  assert.deepEqual([...renders.keys()], ['doc1', 'doc2'])
  // The first one opens, so the second finds another drawing than it started from.
  for (const answer of inspections) await act(async () => { answer(); await settle() })
  assert.equal(renders.get('doc2')!.aborted, true)
})

test('a new drawing is rendered once, on Model', async (t) => {
  const renders: string[] = []
  t.mock.method(globalThis, 'fetch', (url: string) => {
    if (url.includes('/docs/new?')) return Promise.resolve(Response.json({ id: 'new', name: 'Drawing.dxf', bytes: 1, isNew: true }))
    if (url.includes('/inspect')) return Promise.resolve(Response.json({ inspect: { active_layout: 'Model' } }))
    if (url.includes('/drawing.svg?')) renders.push(new URL(url, 'http://localhost').searchParams.get('layout')!)
    return new Promise(() => {})
  })
  await page(t)
  const button = [...window.document.querySelectorAll('button')].find((b) => b.textContent!.includes(en.start.newIn.mm))!
  await act(async () => {
    button.click()
    await settle()
  })
  assert.deepEqual(renders, ['Model'])
})

function mockOpenDrawing(t: TestContext, measurePayload: unknown) {
  t.mock.method(globalThis, 'fetch', (url: string) => {
    if (url.startsWith('/api/docs?')) return Promise.resolve(Response.json({ id: 'large-doc', name: 'plan.dwg', bytes: 1 }))
    if (url.includes('/inspect')) {
      return Promise.resolve(Response.json({
        inspect: {
          active_layout: 'Model',
          layouts: [{ name: 'Model' }],
          visible_entities: 353127,
          probe: { version_code: 'AC1032', file_size_bytes: 1 },
          needs_oda_fallback: false,
          oda_fallback_reason: null,
        },
      }))
    }
    if (url.includes('/drawing.svg?')) {
      return Promise.resolve(new Response(mockSvg, {
        status: 200,
        headers: {
          'content-type': 'image/svg+xml; charset=utf-8',
          'x-cad-layout': 'Model',
          'x-cad-width': '100',
          'x-cad-height': '100',
          'x-cad-bbox': '0,0,100,100',
          'x-cad-elements': '1',
          'x-cad-can-order': '1',
        },
      }))
    }
    if (url.includes('/drawing?')) {
      return Promise.resolve(Response.json({
        canOrder: true, layout: 'Model', width: 100, height: 100, bbox: [0, 0, 100, 100], elements: 1, svg: mockSvg,
      }))
    }
    if (url.includes('/measure?')) return Promise.resolve(Response.json(measurePayload))
    if (url.includes('/layers?')) return Promise.resolve(Response.json({ groups: [{ layer: '0', count: 1 }] }))
    if (url.includes('/layer-table')) return Promise.resolve(Response.json([]))
    if (url.includes('/properties')) return Promise.resolve(Response.json({ showWeights: false, lineTypes: ['Continuous'], dimStyles: [], dimStyle: '', own: {} }))
    if (url.includes('/snap.bin?') || url.includes('/snap?')) return Promise.resolve(Response.json({ layers: [], objects: [], edges: [], ends: [] }))
    if (url.includes('/assistant')) return Promise.resolve(Response.json({ state: 'missing' }))
    return Promise.resolve(new Response(null, { status: 404 }))
  })
}

async function openMockFile() {
  await act(async () => {
    const input = window.document.querySelector('input[type=file]')!
    Object.defineProperty(input, 'files', { configurable: true, value: [new File(['x'], 'plan.dwg')] })
    input.dispatchEvent(new window.Event('change', { bubbles: true }))
    await settle()
  })
  await flush()
}

function useWideScreen(t: TestContext) {
  const prev = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: query.includes('min-width: 1024px'),
    addEventListener() {},
    removeEventListener() {},
  })) as never
  t.after(() => { window.matchMedia = prev })
}

test('degraded measure with null total_net_area keeps viewer and takeoff panel alive', async (t) => {
  useWideScreen(t)
  mockOpenDrawing(t, {
    units: { name: 'Unitless', to_meters: null },
    total_visible_entities: 353127,
    total_linear_length: 2054698.01,
    total_net_area: null,
    loops_incomplete: true,
    degraded: true,
    scale_source: 'uncalibrated',
    by_block: [],
    by_layer: [{ layer: '0', total_length: 2006162.13, closed_area: null }],
  })
  await page(t)
  await openMockFile()

  const root = window.document.getElementById('root')!
  assert.ok(root.childElementCount > 0)
  assert.ok(window.document.querySelector('[data-viewer]'))
  const text = root.textContent ?? ''
  assert.ok(text.includes('—'))
  assert.ok(text.includes(en.takeoff.incomplete))
})

test('an unexpected panel render error is isolated by ErrorBoundary without blanking the viewer', async (t) => {
  useWideScreen(t)
  t.mock.method(console, 'error', () => {})
  mockOpenDrawing(t, {
    units: { name: 'Unitless', to_meters: null },
    by_block: null,
  })
  await page(t)
  await openMockFile()

  assert.ok(window.document.querySelector('[data-viewer]'))
  const alert = window.document.querySelector('[role="alert"]')
  assert.ok(alert)
  assert.ok((alert.textContent ?? '').includes(en.unknownError))
})

test('ErrorBoundary clears a caught failure by itself when its resetKey changes, and only then', async (t) => {
  t.mock.method(console, 'error', () => {})
  // Named in a variable for the same reason as the page.
  const statusFile: string = './ui/Status.tsx'
  const { ErrorBoundary } = await import(statusFile)
  const host = window.document.createElement('div')
  window.document.body.append(host)
  const root = createRoot(host)
  t.after(() => {
    act(() => root.unmount())
    host.remove()
  })
  const Panel = ({ broken }: { broken: boolean }) => {
    if (broken) throw new Error('panel broke')
    return createElement('p', { 'data-panel': '' }, 'fine')
  }
  const show = (resetKey: string, broken: boolean) =>
    act(async () => root.render(createElement(I18nContext, { value: { t: en, fmt: formatFor(en), language: 'en' } as never },
      createElement(ErrorBoundary, { resetKey }, createElement(Panel, { broken })))))
  const state = () => ({ alert: host.querySelector('[role="alert"]') !== null, panel: host.querySelector('[data-panel]') !== null })

  await show('doc-a:Model:takeoff', true)
  assert.deepEqual(state(), { alert: true, panel: false })
  // The same key keeps the failure on screen, even once the child could render again.
  await show('doc-a:Model:takeoff', false)
  assert.deepEqual(state(), { alert: true, panel: false })
  // Another drawing, sheet or tab clears it without a click.
  await show('doc-a:Model:check', false)
  assert.deepEqual(state(), { alert: false, panel: true })
  // And it still catches the next failure after the reset.
  await show('doc-b:Model:check', true)
  assert.deepEqual(state(), { alert: true, panel: false })
})
