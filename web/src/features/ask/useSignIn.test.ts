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
/** Lets the answers and React run until `done` holds, however slow the machine is, and fails with `what` if it never does. */
async function until(done: () => boolean, what: string) {
  for (const end = Date.now() + 5_000; !done(); await settle()) assert.ok(Date.now() < end, `still waiting: ${what}`)
  await settle()
}
const isSettings = (call: Call) => call.path.endsWith('/assistant/settings')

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
  await until(() => seen.now.problem !== undefined, 'the sign-in says what went wrong')
  assert.equal(seen.now.way, undefined)
  assert.equal((seen.now.problem as { code: string }).code, 'AI_SIGN_IN_FAILED')

  // The answer comes in lines, with empty ones while the person is still in the browser.
  await act(async () => seen.now.start('plan'))
  calls.at(-1)!.stream('\n\n{"type":"end","problem":{"code":"AI_SIGN_IN_LATE","message":"No"}}\n')
  await until(() => seen.now.problem !== undefined, 'the streamed sign-in ends')
  assert.equal((seen.now.problem as { code: string }).code, 'AI_SIGN_IN_LATE')
  await act(async () => seen.now.start('plan'))
  calls.at(-1)!.stream('\n')
  await until(() => seen.now.problem !== undefined, 'the broken-off sign-in ends')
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
  await until(() => seen.now.way === undefined, 'the sign-in in the terminal ends the one that waits')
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
  const before = calls.length
  const { seen, close } = await open(() => useSettings(() => {}))
  await act(async () => seen.now.change({ model: 'opus' }))
  const saved = () => calls.slice(before).filter((call) => isSettings(call) && call.body !== undefined)
  assert.equal(saved().length, 0, 'the choice waits for the first answer')
  calls.slice(before).findLast((call) => isSettings(call) && call.body === undefined)!.answer(200, { agreed: ['Anthropic'], search: false, model: 'sonnet' })
  await until(() => saved().length === 1, 'the choice is saved after the first answer')
  assert.deepEqual(saved()[0].body, { model: 'opus' })
  assert.deepEqual({ ...seen.now.settings }, { agreed: ['Anthropic'], search: false, model: 'opus' })
  await close()
})

test('a choice counts at once, also when it could not be saved', async () => {
  const problems: unknown[] = []
  const before = calls.length
  const { seen, close } = await open(() => useSettings((error) => problems.push(error)))
  // All three choices wait on the same first answer; each `change` sends only after it, in the order made.
  await act(async () => {
    seen.now.change({ agree: 'Anthropic' })
    seen.now.change({ effort: null })
    seen.now.change({ model: 'opus' })
  })
  const saved = () => calls.slice(before).filter((call) => isSettings(call) && call.body !== undefined)
  await settle()
  assert.equal(saved().length, 0, 'no choice is sent before the first answer')
  calls.slice(before).findLast((call) => isSettings(call) && call.body === undefined)!.answer(200, { agreed: [], search: false, effort: 'high' })
  await until(() => saved().length === 3, 'all three choices are sent')
  assert.equal(seen.now.isPending, false, 'the first answer arrived')
  assert.deepEqual(saved().map(({ body }) => body), [{ agree: 'Anthropic' }, { effort: null }, { model: 'opus' }], 'each choice is sent as made, in order')
  assert.deepEqual({ ...seen.now.settings }, { agreed: ['Anthropic'], search: false, effort: undefined, model: 'opus' })
  saved()[2].answer(500, { code: 'SETTINGS_NOT_SAVED', message: 'No' })
  await until(() => problems.length > 0, 'the failed save is reported')
  assert.equal(problems.length, 1)
  assert.equal(seen.now.settings.model, 'opus')
  await close()
})
