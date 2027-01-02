import assert from 'node:assert/strict'
import { register } from 'node:module'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import { ANTHROPIC, ANTIGRAVITY, type AiSettings, type AiStatus, type Question } from '../../../shared/chat.ts'

register(
  `data:text/javascript,${encodeURIComponent(
    'export async function load(url, context, next) { return /\\.(svg|css)(\\?.*)?$/.test(url) ? { format: "module", source: "export default \\"<svg></svg>\\"", shortCircuit: true } : next(url, context) }',
  )}`,
)

const { window } = new JSDOM('<div id="root"></div><div id="panel"></div>', { url: 'http://localhost/', pretendToBeVisual: true })
for (const name of ['window', 'document', 'localStorage', 'HTMLElement', 'HTMLInputElement', 'HTMLTextAreaElement', 'FileReader', 'Element', 'Node', 'MutationObserver', 'getComputedStyle', 'requestAnimationFrame', 'cancelAnimationFrame'] as const) {
  Object.defineProperty(globalThis, name, { value: name === 'window' ? window : window[name], configurable: true, writable: true })
}
class Watcher { observe() {} disconnect() {} unobserve() {} }
Object.assign(globalThis, { ResizeObserver: Watcher, IntersectionObserver: Watcher, IS_REACT_ACT_ENVIRONMENT: true })
window.matchMedia = (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never
window.HTMLElement.prototype.getAnimations = () => []
window.HTMLElement.prototype.animate = (() => ({ finished: Promise.resolve(), cancel() {}, addEventListener() {} })) as never
window.HTMLElement.prototype.scrollTo = () => {}
window.HTMLElement.prototype.scrollIntoView = () => {}

const React = await import('react')
const { act, createElement } = React
Object.assign(globalThis, { React })
const { createRoot } = await import('react-dom/client')
const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
const { I18nContext } = await import('../../i18n/useI18n.ts')
const { en } = await import('../../i18n/en.ts')
const askFile: string = './Ask.tsx'
const { default: Ask } = await import(askFile)
const menuFile: string = './AiMenu.tsx'
const { AiMenu } = await import(menuFile)

const status: AiStatus = {
  state: 'ready',
  program: 'claude',
  programs: [
    { id: 'claude', name: 'Claude Code', service: ANTHROPIC, state: 'ready', pays: 'plan' },
    { id: 'agy', name: 'Antigravity', service: ANTIGRAVITY, state: 'ready' },
  ],
}

test('a chat keeps its program, and choosing another one starts a new chat', async (t) => {
  let settings: AiSettings = { agreed: [ANTHROPIC, ANTIGRAVITY], search: true, program: 'claude' }
  const asked: Question[] = []
  let finish: (() => void) | undefined
  const urls: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string, init?: RequestInit) => {
    urls.push(url)
    if (url.startsWith('/api/assistant?') || url === '/api/assistant') return Response.json(status)
    if (url === '/api/assistant/settings') {
      if (init?.method === 'POST') settings = { ...settings, ...JSON.parse(String(init.body)) }
      return Response.json(settings)
    }
    if (url.endsWith('/ask')) {
      asked.push(JSON.parse(String(init!.body)))
      const body = new ReadableStream({ start(stream) { finish = () => { stream.enqueue(new TextEncoder().encode('{"type":"text","text":"Done."}\n{"type":"end"}\n')); stream.close() } } })
      return new Response(body)
    }
    return Response.json({})
  })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity, refetchOnWindowFocus: false } } })
  const root = createRoot(window.document.getElementById('root')!)
  const panel = window.document.getElementById('panel')!
  const nothing = () => {}
  const signIn = { start: nothing, cancel: nothing }
  const props = {
    about: { docId: 'd', layout: 'Model', selected: [] }, changing: false, inPanel: true, panel, wide: false, signIn,
    onWide: nothing, onOpen: nothing, onClose: nothing, onFollow: nothing, onStart: nothing, onShow: nothing, onProblem: nothing,
    onDraft: nothing, onDoing: nothing, onEscape: () => false, isDrawing: false,
  }
  const settle = () => act(() => new Promise((done) => setTimeout(done, 40)))
  const button = (text: string, within: ParentNode = panel) => [...within.querySelectorAll('button')].find((one) => one.textContent?.includes(text))!
  const radios = () => [...window.document.querySelectorAll<HTMLButtonElement>('#root [role="radio"]')]
  try {
    await act(async () => root.render(
      createElement(QueryClientProvider, { client }, createElement(I18nContext, { value: { t: en, language: 'en' } as never },
        createElement(AiMenu, { signIn, enabled: true, asRow: true }), createElement(Ask, props))),
    ))
    await settle()
    assert.match(panel.textContent!, /Claude measures the open drawing/)
    act(() => window.document.querySelector<HTMLButtonElement>('#root button')!.click())
    act(() => button(en.ask.questions.summary).click())
    await settle()
    assert.equal(asked.length, 1)
    // While the answer runs, nothing can be switched, and the menu says why.
    assert.ok(radios().every((one) => one.disabled), 'locked while the answer runs')
    assert.match(window.document.getElementById('root')!.textContent!, /Wait until the answer is over/)
    act(() => finish!())
    await settle()
    assert.ok(radios().every((one) => !one.disabled), 'free again')

    // What the program on this computer says changes by itself, here from another window. The chat stays.
    await act(async () => client.setQueryData(['ai-settings'], { ...settings, program: 'agy' }))
    await settle()
    assert.match(panel.textContent!, /Done\./, 'the chat is still there')
    assert.match(window.document.querySelector('#root button')!.textContent!, /Claude Code/, 'the menu shows the program of the chat')

    // The person chooses the other one: a new chat, in its words.
    act(() => radios()[1]!.click())
    await settle()
    assert.doesNotMatch(panel.textContent!, /Done\./)
    assert.match(panel.textContent!, /Antigravity measures the open drawing/)
    assert.doesNotMatch(panel.textContent!, /Claude/)
    // It has no web search, and no PDF: neither is offered, nor sent.
    act(() => panel.querySelector<HTMLButtonElement>(`[aria-label="${en.ask.more}"]`)!.click())
    assert.doesNotMatch(panel.textContent!, /Search the web/)
    assert.match(panel.textContent!, /Images, text/)
    assert.doesNotMatch(panel.textContent!, /PDF/)
    act(() => button(en.ask.questions.blocks).click())
    await settle()
    assert.deepEqual(asked.map(({ search }) => search), [true, false])
    assert.deepEqual(asked.map(({ program }) => program), ['claude', 'agy'])
    act(() => finish!())
    await settle()
  } finally {
    act(() => root.unmount())
    client.clear()
  }
})
