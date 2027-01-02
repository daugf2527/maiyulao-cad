import assert from 'node:assert/strict'
import { register } from 'node:module'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import { ANTHROPIC, ANTIGRAVITY, type AiStatus, type ProgramId } from '../../../shared/chat.ts'

register(
  `data:text/javascript,${encodeURIComponent(
    'export async function load(url, context, next) { return /\\.svg(\\?.*)?$/.test(url) ? { format: "module", source: "export default \\"<svg></svg>\\"", shortCircuit: true } : next(url, context) }',
  )}`,
)

const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, {
  window,
  document: window.document,
  localStorage: window.localStorage,
  HTMLElement: window.HTMLElement,
  Element: window.Element,
  Node: window.Node,
  MutationObserver: window.MutationObserver,
  ResizeObserver: class { observe() {} disconnect() {} unobserve() {} },
  IS_REACT_ACT_ENVIRONMENT: true,
})
window.matchMedia = (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never
window.HTMLElement.prototype.getAnimations = () => []

const React = await import('react')
const { act, createElement } = React
Object.assign(globalThis, { React })
const { createRoot } = await import('react-dom/client')
const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
const { I18nContext } = await import('../../i18n/useI18n.ts')
const { en } = await import('../../i18n/en.ts')
const setUpFile: string = './SetUp.tsx'
const { SetUp } = await import(setUpFile)
const menuFile: string = './AiMenu.tsx'
const { AiMenu } = await import(menuFile)

test('SetUp offers switching to another ready program when active program is signed out', () => {
  const switched: ProgramId[] = []
  const container = window.document.getElementById('root')!
  const root = createRoot(container)
  try {
    act(() => {
      root.render(
        createElement(
          I18nContext,
          { value: { t: en, language: 'en' } as never },
          createElement(SetUp, {
            state: 'signed-out',
            program: 'claude',
            signIn: { start: () => {}, cancel: () => {} },
            checking: false,
            onCheck: () => {},
            otherReady: { id: 'agy', name: 'Antigravity', service: ANTIGRAVITY, state: 'ready' },
            onSwitch: (id: ProgramId) => switched.push(id),
          }),
        ),
      )
    })
    const btn = [...container.querySelectorAll('button')].find((b) => b.textContent === 'Use Antigravity')
    assert.ok(btn, 'Use Antigravity button rendered')
    act(() => btn.click())
    assert.deepEqual(switched, ['agy'])
  } finally {
    act(() => root.unmount())
  }
})

test('AiMenu lists registered programs and switches between Claude Code and Antigravity', async (t) => {
  const posted: unknown[] = []
  const multiStatus: AiStatus = {
    state: 'ready',
    program: 'claude',
    programs: [
      { id: 'claude', name: 'Claude Code', service: ANTHROPIC, state: 'ready', pays: 'plan' },
      { id: 'agy', name: 'Antigravity', service: ANTIGRAVITY, state: 'ready', pays: 'plan' },
    ],
  }
  t.mock.method(globalThis, 'fetch', (url: string, init?: RequestInit) => {
    if (url === '/api/assistant') return Promise.resolve(Response.json(multiStatus))
    if (url === '/api/assistant/settings' && init?.method === 'POST') {
      const body = JSON.parse(String(init.body))
      posted.push(body)
      return Promise.resolve(Response.json({ agreed: [], search: false, program: body.program }))
    }
    if (url === '/api/assistant/settings') return Promise.resolve(Response.json({ agreed: [], search: false }))
    return Promise.resolve(Response.json({}))
  })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
  const container = window.document.getElementById('root')!
  const root = createRoot(container)
  const settle = () => new Promise((done) => setTimeout(done, 20))
  try {
    act(() => {
      root.render(
        createElement(
          QueryClientProvider,
          { client },
          createElement(
            I18nContext,
            { value: { t: en, language: 'en' } as never },
            createElement(AiMenu, { signIn: { start: () => {}, cancel: () => {} }, enabled: true, asRow: true }),
          ),
        ),
      )
    })
    await act(settle)
    const trigger = container.querySelector('button')!
    assert.match(trigger.textContent ?? '', /Claude Code/)
    act(() => trigger.click())
    const radios = [...container.querySelectorAll('[role="radio"]')]
    assert.equal(radios.length, 2)
    assert.match(radios[0]!.textContent ?? '', /Claude Code/)
    assert.match(radios[1]!.textContent ?? '', /Antigravity/)
    // One stop for Tab, and every arrow chooses the other one.
    assert.deepEqual(radios.map((radio) => (radio as HTMLButtonElement).tabIndex), [0, -1])
    const press = (key: string) => act(() => void (window.document.activeElement as Element).dispatchEvent(new window.KeyboardEvent('keydown', { key, bubbles: true })))
    ;(radios[0] as HTMLButtonElement).focus()
    for (const [key, to] of [['ArrowRight', 1], ['ArrowLeft', 0], ['ArrowDown', 1], ['ArrowUp', 0]] as const) {
      press(key)
      await act(settle)
      assert.equal(window.document.activeElement, radios[to], key)
      assert.equal(radios[to]!.getAttribute('aria-checked'), 'true', key)
    }
    posted.length = 0
    act(() => (radios[1] as HTMLButtonElement).click())
    await act(settle)
    assert.deepEqual(posted, [{ program: 'agy' }])
  } finally {
    act(() => root.unmount())
    client.clear()
  }
})

test('only choosing Antigravity asks it, not the page load or opening the menu', async (t) => {
  const urls: string[] = []
  const programs = (state: 'ready' | 'unchecked') => ({
    state: 'ready', program: 'claude',
    programs: [
      { id: 'claude', name: 'Claude Code', service: ANTHROPIC, state: 'ready' },
      { id: 'agy', name: 'Antigravity', service: ANTIGRAVITY, state },
    ],
  })
  t.mock.method(globalThis, 'fetch', (url: string) => {
    urls.push(url)
    if (url === '/api/assistant') return Promise.resolve(Response.json(programs('unchecked')))
    if (url === '/api/assistant?program=agy') return Promise.resolve(Response.json(programs('ready')))
    return Promise.resolve(Response.json({ agreed: [], search: false }))
  })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
  const container = window.document.getElementById('root')!
  const root = createRoot(container)
  const settle = () => new Promise((done) => setTimeout(done, 20))
  try {
    act(() => {
      root.render(
        createElement(
          QueryClientProvider,
          { client },
          createElement(I18nContext, { value: { t: en, language: 'en' } as never }, createElement(AiMenu, { signIn: { start: () => {}, cancel: () => {} }, enabled: true, asRow: true })),
        ),
      )
    })
    await act(settle)
    assert.ok(!urls.some((url) => url.includes('program=agy')), 'not before the menu is opened')
    act(() => container.querySelector('button')!.click())
    await act(settle)
    assert.ok(!urls.some((url) => url.includes('program=agy')), 'its status comes from Google, and nobody chose it yet')
    const radio = container.querySelectorAll<HTMLButtonElement>('[role="radio"]')[1]!
    assert.match(radio.textContent!, /Installed/)
    act(() => radio.click())
    const shown = () => container.querySelectorAll('[role="radio"]')[1]!.textContent!
    for (let i = 0; i < 100 && !shown().includes('Ready'); i++) await act(settle)
    assert.ok(urls.includes('/api/assistant?program=agy'))
    assert.match(shown(), /Ready/)
  } finally {
    act(() => root.unmount())
    client.clear()
  }
})
