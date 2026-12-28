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
  HTMLElement: window.HTMLElement, Element: window.Element, Node: window.Node,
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

const settle = () => new Promise((done) => setTimeout(done, 10))
/** The whole page, with a server that the test answers for. */
async function page(t: TestContext) {
  const client = new QueryClient()
  const root = createRoot(window.document.getElementById('root')!)
  t.after(() => {
    act(() => root.unmount())
    client.clear()
  })
  await act(async () => root.render(createElement(QueryClientProvider, { client }, createElement(I18nContext, { value: { t: en, language: 'en' } as never }, createElement(App)))))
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
