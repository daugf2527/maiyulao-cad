import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'

const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement } = await import('react')
const { createRoot } = await import('react-dom/client')
const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
const { useSignIn } = await import('./useSignIn.ts')
const { useSettings } = await import('./useSettings.ts')

type Call = { path: string; body: unknown; signal?: AbortSignal | null; answer: (status: number, body: unknown) => void; stream: (lines: string) => void }
const calls: Call[] = []
globalThis.fetch = (path, init) =>
  new Promise((resolve, reject) => {
    const signal = init?.signal
    signal?.addEventListener('abort', () => reject(new DOMException('stopped', 'AbortError')))
    calls.push({ path: String(path), body: init?.body && JSON.parse(String(init.body)), signal, answer: (status, body) => resolve(Response.json(body, { status })), stream: (lines) => resolve(new Response(lines)) })
  })

async function open<T>(use: () => T) {
  const root = createRoot(window.document.getElementById('root')!)
  const seen = {} as { now: T }
  const Page = () => {
    seen.now = use()
    return null
  }
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root.render(createElement(QueryClientProvider, { client }, createElement(Page))))
  const close = async () => {
    await act(() => root.unmount())
    client.clear()
  }
  return { seen, client, close }
}
const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 5)))

test('a sign-in waits, can be cancelled or replaced, and says what went wrong', async () => {
  const { seen, close } = await open(useSignIn)
  await act(async () => seen.now.start('plan'))
  assert.deepEqual([seen.now.way, calls.at(-1)?.body], ['plan', { way: 'plan' }])
  await act(async () => seen.now.cancel())
  assert.ok(calls.at(-1)?.signal?.aborted)
  await settle()
  assert.deepEqual([seen.now.way, seen.now.problem], [undefined, undefined])

  await act(async () => seen.now.start('plan'))
  await act(async () => seen.now.start('console'))
  assert.ok(calls.at(-2)?.signal?.aborted)
  await settle()
  assert.equal(seen.now.way, 'console', 'the end of the first one changes nothing')
  calls.at(-1)!.answer(503, { code: 'AI_SIGN_IN_FAILED', message: 'No' })
  await settle()
  assert.equal(seen.now.way, undefined)
  assert.equal((seen.now.problem as { code: string }).code, 'AI_SIGN_IN_FAILED')

  // The answer comes in lines, with empty ones while the person is still in the browser.
  await act(async () => seen.now.start('plan'))
  calls.at(-1)!.stream('\n\n{"type":"end","problem":{"code":"AI_SIGN_IN_LATE","message":"No"}}\n')
  await settle()
  assert.equal((seen.now.problem as { code: string }).code, 'AI_SIGN_IN_LATE')
  await act(async () => seen.now.start('plan'))
  calls.at(-1)!.stream('\n')
  await settle()
  assert.equal((seen.now.problem as { code: string }).code, 'HELPER_DOWN', 'it broke off')

  await act(async () => seen.now.start('plan'))
  assert.equal(seen.now.problem, undefined)
  await close()
  assert.ok(calls.at(-1)?.signal?.aborted, 'nobody waits for it any more')
})

test('a sign-in in the terminal ends the one that waits', async () => {
  const { seen, client, close } = await open(useSignIn)
  const say = (state: string) => act(async () => void client.setQueryData(['assistant'], { state }))
  await say('signed-out')
  await act(async () => seen.now.start('plan'))
  await say('signed-out')
  assert.equal(seen.now.way, 'plan')
  await say('ready')
  await settle()
  assert.equal(seen.now.way, undefined)
  assert.ok(calls.at(-1)?.signal?.aborted)
  // Another account for a program that is ready.
  await act(async () => seen.now.start('console'))
  await say('ready')
  await settle()
  assert.equal(seen.now.way, 'console')
  await close()
})

test('a choice before the settings arrive is not undone by them', async () => {
  const { seen, close } = await open(() => useSettings(() => {}))
  await act(async () => seen.now.change({ model: 'opus' }))
  calls.findLast(({ body }) => !body)!.answer(200, { agreed: ['Anthropic'], search: false, model: 'sonnet' })
  await settle()
  assert.deepEqual({ ...seen.now.settings }, { agreed: ['Anthropic'], search: false, model: 'opus' })
  await close()
})

test('a choice counts at once, also when it could not be saved', async () => {
  const problems: unknown[] = []
  const { seen, close } = await open(() => useSettings((error) => problems.push(error)))
  calls.at(-1)!.answer(200, { agreed: [], search: false, effort: 'high' })
  await settle()
  await act(async () => {
    seen.now.change({ agree: 'Anthropic' })
    seen.now.change({ effort: null })
    seen.now.change({ model: 'opus' })
  })
  await settle()
  assert.deepEqual({ ...seen.now.settings }, { agreed: ['Anthropic'], search: false, effort: undefined, model: 'opus' })
  calls.at(-1)!.answer(500, { code: 'SETTINGS_NOT_SAVED', message: 'No' })
  await settle()
  assert.equal(problems.length, 1)
  assert.equal(seen.now.settings.model, 'opus')
  await close()
})
