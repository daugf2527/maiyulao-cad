import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { connect } from 'node:net'
import type { Server } from 'node:http'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { serve } from '@hono/node-server'
import type { AddressInfo } from 'node:net'
import { MAX_FILE_BYTES } from '../../shared/chat.ts'

const temp = mkdtempSync(path.join(tmpdir(), 'ask-test-'))
const LOG = path.join(temp, 'log')
const standIn = (name: string) => fileURLToPath(new URL(`../assistant/testing/${name}.mjs`, import.meta.url))
Object.assign(process.env, { STAND_IN_LOG: LOG, MAIYULAO_CLAUDE_BIN: standIn('claude'), MAIYULAO_AGY_BIN: path.join(temp, 'no-agy'), MAIYULAO_CAD_BIN: standIn('cad'), CLAUDE_CONFIG_DIR: temp })
const { app } = await import('../app.ts')
const { closeChats } = await import('../assistant/chats.ts')
const { cleanUp, addUpload } = await import('../documents/store.ts')

const server = serve({ fetch: app.fetch, port: 0, hostname: '127.0.0.1' })
await once(server, 'listening')
const { port } = server.address() as AddressInfo
const failures: unknown[] = []
const keep = (error: unknown) => void failures.push(error)
process.on('uncaughtException', keep).on('unhandledRejection', keep)

after(async () => {
  // No new requests first, then nothing that still answers or writes, and only then the folders.
  const closed = new Promise((resolve) => server.close(resolve))
  ;(server as Server).closeAllConnections()
  await closeChats()
  await closed
  cleanUp()
  rmSync(temp, { recursive: true, force: true })
})

const headers = { 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' }
const ask = (id: string, question: string) =>
  fetch(`http://127.0.0.1:${port}/api/docs/${id}/ask`, { method: 'POST', headers, body: JSON.stringify({ chat: randomUUID(), turn: randomUUID(), after: [], question, layout: 'Model', selected: [], service: 'Anthropic' }) })
const openPlan = async () => (await addUpload('plan.dxf', 6, (async function* () { yield Buffer.from('0\nEOF\n') })())).id
const logged = () => readFileSync(LOG, 'utf8').trim().split('\n').map((line) => JSON.parse(line) as Record<string, unknown>)
const decoder = new TextDecoder()
/** Reads until the first words of the answer are there. */
const firstWords = async (response: Response) => {
  const reader = response.body!.getReader()
  let seen = ''
  while (!seen.includes('"text"')) {
    const { value, done } = await reader.read()
    if (done) assert.fail(`no words: ${seen}`)
    seen += decoder.decode(value, { stream: true })
  }
  return reader
}
/** Every program that wrote into the log: Claude Code, the CAD program and those that tidy up. */
const writers = () => logged().flatMap(({ pid, cad }) => [pid, cad].filter((one): one is number => typeof one === 'number'))

const isRunning = (pid: number) => {
  try {
    return process.kill(pid, 0)
  } catch {
    return false
  }
}

test('a connection that breaks in the middle of an answer ends the answer, and nothing else', { timeout: 20_000 }, async () => {
  const { id } = await addUpload('plan.dxf', 6, (async function* () { yield Buffer.from('0\nEOF\n') })())
  // At many different moments: before the first word, between words, and near the end.
  const broken = Array.from({ length: 10 }, async (_, i) => {
    const body = JSON.stringify({ chat: randomUUID(), turn: randomUUID(), after: [], question: i % 2 ? 'FOREVER' : 'USE ask `1`', layout: 'Model', selected: [], service: 'Anthropic' })
    const socket = connect(port, '127.0.0.1')
    socket.on('error', () => {})
    await once(socket, 'connect')
    socket.write(`POST /api/docs/${id}/ask HTTP/1.1\r\nHost: localhost:${port}\r\nx-maiyulao-client: web\r\nsec-fetch-site: same-origin\r\nContent-Length: ${body.length}\r\n\r\n${body}`)
    // The first two break at once, the others when the first words are there.
    let seen = ''
    if (i > 1) for await (const piece of socket.iterator({ destroyOnReturn: false })) if ((seen += piece).includes('"text"')) break
    await new Promise((resolve) => setTimeout(resolve, i * 35))
    socket.resetAndDestroy()
  })
  await Promise.all(broken)
  const pids = () => readFileSync(LOG, 'utf8').trim().split('\n').map((line) => JSON.parse(line) as { args?: string[]; pid: number }).filter(({ args }) => args).map(({ pid }) => pid)
  for (let i = 0; i < 200 && pids().some(isRunning); i++) await new Promise((resolve) => setTimeout(resolve, 20))
  await new Promise((resolve) => setTimeout(resolve, 200))
  assert.ok(pids().length > 0 && !pids().some(isRunning))
  assert.deepEqual(failures, [])
  const alive = await fetch(`http://127.0.0.1:${port}/api/assistant`, { headers: { 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' } })
  assert.equal(alive.status, 200)
})

test('files of exactly the most are taken, whatever the padding of their base64', async () => {
  const { id } = await addUpload('plan.dxf', 6, (async function* () { yield Buffer.from('0\nEOF\n') })())
  // One ends in "=" and the other in "==".
  const status = async (...sizes: number[]) => {
    const files = sizes.map((size) => ({ name: 'a.pdf', type: 'application/pdf', data: Buffer.alloc(size).toString('base64') }))
    const body = JSON.stringify({ chat: randomUUID(), turn: randomUUID(), after: [], question: 'USE ask `1`', layout: 'Model', selected: [], service: 'Anthropic', files })
    const response = await fetch(`http://localhost:${port}/api/docs/${id}/ask`, { method: 'POST', headers: { 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' }, body })
    await response.body?.cancel()
    return response.status
  }
  const half = MAX_FILE_BYTES / 2
  assert.equal(await status(half - 1, half + 1), 200)
  assert.equal(await status(half - 1, half + 2), 422)
})

test('closing waits until nothing that a chat started can write any more, and starts nothing new meanwhile', { timeout: 20_000 }, async () => {
  process.env.STAND_IN_SLOW_PURGE = '1'
  try {
    const id = await openPlan()
    // A page that leaves in the middle of an answer, just before the helper stops. Claude Code then still saves the chat.
    const reader = await firstWords(await ask(id, 'FOREVER LATE'))
    await reader.cancel()
    const before = logged().filter(({ args }) => args).length
    const closing = closeChats()
    const refused = await (await ask(id, 'USE ask `1`')).text()
    assert.deepEqual(JSON.parse(refused.trim().split('\n').at(-1)!).problem?.code, 'HELPER_DOWN')
    await closing
    const written = readFileSync(LOG, 'utf8')
    // What wrote late was waited for: the answer that saved its chat, and the programs that tidied up after the chats.
    assert.ok(logged().some(({ late }) => late))
    assert.ok(logged().some(({ purge }) => purge))
    assert.equal(logged().filter(({ args }) => args).length, before)
    assert.deepEqual(writers().filter(isRunning), [])
    await new Promise((resolve) => setTimeout(resolve, 600))
    assert.equal(readFileSync(LOG, 'utf8'), written)
    // The helper answers again afterwards, as after a restart of the page's server.
    const again = await ask(id, 'USE ask `1`')
    assert.equal(again.status, 200)
    assert.match(await again.text(), /There are 12 doors/)
  } finally {
    delete process.env.STAND_IN_SLOW_PURGE
  }
})

test('closing says which programs did not stop in time, and goes on stopping them', { timeout: 20_000 }, async () => {
  const id = await openPlan()
  // It does not hear the request to end, so only the kill after the grace period ends it.
  const reader = await firstWords(await ask(id, 'FOREVER STUBBORN'))
  const stubborn = logged().filter(({ args }) => args).at(-1)!.pid as number
  await assert.rejects(closeChats(300), (error: Error) => {
    assert.match(error.message, /did not stop within 300 ms/)
    assert.match(error.message, new RegExp(`\\b${stubborn}\\b`))
    return true
  })
  assert.ok(isRunning(stubborn))
  await closeChats()
  assert.ok(!isRunning(stubborn))
  await reader.cancel()
})
