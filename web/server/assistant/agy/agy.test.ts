import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, afterEach, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { ANTIGRAVITY, ANTHROPIC, type AiStatus, type ChatEvent } from '../../../shared/chat.ts'
import type { Json } from '../../cli/run.ts'

const temp = mkdtempSync(path.join(tmpdir(), 'agy-test-'))
const LOG = path.join(temp, 'log')
const standIn = (name: string) => fileURLToPath(new URL(`../testing/${name}.mjs`, import.meta.url))
Object.assign(process.env, {
  STAND_IN_LOG: LOG,
  MAIYULAO_CLAUDE_BIN: standIn('claude'),
  MAIYULAO_AGY_BIN: standIn('agy'),
  MAIYULAO_CAD_BIN: standIn('cad'),
  CLAUDE_CONFIG_DIR: temp,
  MAIYULAO_WEB_SETTINGS: path.join(temp, 'web.json'),
})

const { app } = await import('../../app.ts')
const { closeChats } = await import('../chats.ts')
const { addUpload, cleanUp } = await import('../../documents/store.ts')

after(async () => {
  await closeChats()
  cleanUp()
  rmSync(temp, { recursive: true, force: true })
})

const headers = { host: 'localhost:5173', 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' }
const from = { incoming: { socket: { remoteAddress: '127.0.0.1' } } }
const request = (url: string, init: RequestInit = {}) => app.request(`http://localhost:5173/api${url}`, { headers, ...init }, from)
const post = (url: string, body: object) => request(url, { method: 'POST', body: JSON.stringify(body) })
const openPlan = async () => (await addUpload('plan.dxf', 6, (async function* () { yield Buffer.from('0\nEOF\n') })())).id
const eventsOf = (text: string): ChatEvent[] => text.trim().split('\n').filter(Boolean).map((line) => JSON.parse(line) as ChatEvent)
const textOf = (events: ChatEvent[]) => events.flatMap((event) => (event.type === 'text' ? [event.text] : [])).join('')
const usedChats: string[] = []

afterEach(async () => {
  delete process.env.STAND_IN_AGY_SIGNED_OUT
  delete process.env.STAND_IN_AGY_LOGIN_FAIL
  delete process.env.STAND_IN_AGY_LOGIN_HANG
  delete process.env.STAND_IN_SIGNED_OUT
  process.env.MAIYULAO_AGY_BIN = standIn('agy')
  process.env.MAIYULAO_CLAUDE_BIN = standIn('claude')
  rmSync(`${LOG}.agy-signed-in`, { force: true })
  rmSync(process.env.MAIYULAO_WEB_SETTINGS!, { force: true })
  await Promise.all(usedChats.splice(0).map((id) => request(`/chats/${id}`, { method: 'DELETE' })))
})

test('multi-harness status reports claude and agy, handles signed-out/missing, and auto-picks ready harness', async () => {
  // A plain load asks Claude Code, and only looks whether Antigravity is there.
  const load = (await (await request('/assistant')).json()) as AiStatus
  assert.deepEqual(load.programs?.map(({ id, state }) => [id, state]), [['claude', 'ready'], ['agy', 'unchecked']])
  await request('/assistant?program=agy')
  const status = (await (await request('/assistant')).json()) as AiStatus
  assert.equal(status.program, 'claude')
  assert.deepEqual(status.programs?.map(({ id, state }) => [id, state]), [['claude', 'ready'], ['agy', 'ready']])
  const agyEntry = status.programs?.find(({ id }) => id === 'agy')
  assert.ok(agyEntry)
  assert.equal(agyEntry.service, ANTIGRAVITY)
  assert.deepEqual(agyEntry.models?.map(({ id, efforts }) => [id, efforts]), [
    ['gemini-4-neon', ['low', 'high']],
    ['claude-sonnet-5-5', ['medium']],
  ])

  // When Claude Code is missing and Antigravity is ready, auto-pick Antigravity.
  process.env.MAIYULAO_CLAUDE_BIN = path.join(temp, 'missing-claude')
  const auto = (await (await request('/assistant')).json()) as AiStatus
  assert.equal(auto.program, 'agy')
  assert.equal(auto.state, 'ready')

  // When Antigravity is signed out, signIn runs `agy acp --login` and refreshes status.
  process.env.STAND_IN_AGY_SIGNED_OUT = '1'
  const signedOut = (await (await request('/assistant?program=agy')).json()) as AiStatus
  assert.equal(signedOut.state, 'signed-out')
  const signIn = async () => eventsOf(await (await post('/assistant/sign-in', { way: 'google', program: 'agy' })).text()).at(-1)
  // Only Google: a way of Claude Code starts nothing.
  const logins = () => readFileSync(LOG, 'utf8').split('\n').filter((line) => line.includes('"agyLogin"')).length
  const before = logins()
  for (const way of ['plan', 'console']) {
    const other = eventsOf(await (await post('/assistant/sign-in', { way, program: 'agy' })).text()).at(-1)
    assert.ok(other?.type === 'end' && other.problem?.code === 'AI_SIGN_IN_FAILED', way)
  }
  assert.equal(logins(), before)
  process.env.STAND_IN_AGY_LOGIN_FAIL = '1'
  const failed = await signIn()
  assert.ok(failed?.type === 'end' && failed.problem?.code === 'AI_SIGN_IN_FAILED')
  delete process.env.STAND_IN_AGY_LOGIN_FAIL
  assert.deepEqual(await signIn(), { type: 'end' })
  const readyAgain = (await (await request('/assistant?program=agy')).json()) as AiStatus
  assert.equal(readyAgain.state, 'ready')

  // Missing agy binary reports missing.
  process.env.MAIYULAO_AGY_BIN = path.join(temp, 'missing-agy')
  const missing = (await (await request('/assistant?program=agy')).json()) as AiStatus
  assert.equal(missing.state, 'missing')
})

test('closing the chats also stops a sign-in to Antigravity', async () => {
  process.env.STAND_IN_AGY_LOGIN_HANG = '1'
  const logins = () => readFileSync(LOG, 'utf8').split('\n').filter((line) => line.includes('"agyLogin"')).length
  const count = logins()
  const waiting = Promise.resolve(post('/assistant/sign-in', { way: 'google', program: 'agy' })).then((answer) => answer.text())
  while (logins() === count) await new Promise((resolve) => setTimeout(resolve, 20))
  await closeChats()
  const end = eventsOf(await waiting).at(-1)
  assert.ok(end?.type === 'end' && end.problem?.code === 'CANCELLED')
})

test('stopping a sign-in to Antigravity leaves the browser that it opened', { skip: process.platform === 'win32' }, async () => {
  Object.assign(process.env, { STAND_IN_AGY_LOGIN_HANG: '1', STAND_IN_AGY_LOGIN_BROWSER: '1' })
  const browsers = () => readFileSync(LOG, 'utf8').split('\n').filter((line) => line.includes('"agyBrowser"')).map((line) => JSON.parse(line).agyBrowser as number)
  const count = browsers().length
  const waiting = Promise.resolve(post('/assistant/sign-in', { way: 'google', program: 'agy' })).then((answer) => answer.text())
  while (browsers().length === count) await new Promise((resolve) => setTimeout(resolve, 20))
  const browser = browsers().at(-1)!
  try {
    // The helper ends while the person is still signing in: `agy` stops, the browser in its group does not.
    await closeChats()
    const end = eventsOf(await waiting).at(-1)
    assert.ok(end?.type === 'end' && end.problem?.code === 'CANCELLED')
    assert.doesNotThrow(() => process.kill(browser, 0), 'the browser is still there')
  } finally {
    try {
      process.kill(browser, 'SIGKILL')
    } catch {}
  }
})

test('switching between claude and agy preserves per-program model/effort settings and isolates sessions', async () => {
  await post('/assistant/settings', { program: 'claude', model: 'opus', effort: 'high' })
  await post('/assistant/settings', { program: 'agy', model: 'gemini-4-neon', effort: 'low' })
  let saved = (await (await request('/assistant/settings')).json()) as Json
  assert.equal(saved.program, 'agy')
  assert.deepEqual([saved.model, saved.effort], ['gemini-4-neon', 'low'])

  // Switching back to claude restores claude's saved model/effort without losing agy's.
  await post('/assistant/settings', { program: 'claude' })
  saved = (await (await request('/assistant/settings')).json()) as Json
  assert.equal(saved.program, 'claude')
  assert.deepEqual([saved.model, saved.effort], ['opus', 'high'])
  assert.deepEqual((saved.choices as Json).agy, { model: 'gemini-4-neon', effort: 'low' })

  // Even if the same chat ID switches program, Claude's session ID is never passed to agy `session/fork`.
  const doc = await openPlan()
  const chat = randomUUID()
  usedChats.push(chat)
  const turn1 = randomUUID()
  await (await post(`/docs/${doc}/ask`, { chat, turn: turn1, after: [], program: 'claude', service: ANTHROPIC, layout: 'Model', selected: [], question: 'Hello Claude' })).text()
  const turn2 = randomUUID()
  const agyRes = await (await post(`/docs/${doc}/ask`, { chat, turn: turn2, after: [turn1], program: 'agy', service: ANTIGRAVITY, layout: 'Model', selected: [], question: 'Hello Agy' })).text()
  assert.match(textOf(eventsOf(agyRes)), /^agy-reply:/)
  const logs = readFileSync(LOG, 'utf8').trim().split('\n').map((l) => JSON.parse(l) as Json)
  const lastSession = logs.findLast((entry) => entry.agySession)
  assert.equal(lastSession?.agySession, 'session/new', 'switching harnesses starts a new session instead of forking Claude session')
})
