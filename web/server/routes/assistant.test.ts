import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { connect } from 'node:net'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { serve } from '@hono/node-server'
import type { AddressInfo } from 'node:net'

const temp = mkdtempSync(path.join(tmpdir(), 'ask-test-'))
const LOG = path.join(temp, 'log')
const standIn = (name: string) => fileURLToPath(new URL(`../assistant/testing/${name}.mjs`, import.meta.url))
Object.assign(process.env, { STAND_IN_LOG: LOG, MAIYULAO_CLAUDE_BIN: standIn('claude'), MAIYULAO_CAD_BIN: standIn('cad'), CLAUDE_CONFIG_DIR: temp })
const { app } = await import('../app.ts')
const { stopChats } = await import('../assistant/chats.ts')
const { cleanUp, addUpload } = await import('../documents/store.ts')

const server = serve({ fetch: app.fetch, port: 0, hostname: '127.0.0.1' })
await once(server, 'listening')
const { port } = server.address() as AddressInfo
const failures: unknown[] = []
const keep = (error: unknown) => void failures.push(error)
process.on('uncaughtException', keep).on('unhandledRejection', keep)

after(() => {
  stopChats()
  cleanUp()
  server.close()
  rmSync(temp, { recursive: true, force: true })
})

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
    const body = JSON.stringify({ chat: randomUUID(), question: i % 2 ? 'FOREVER' : 'USE ask `1`', layout: 'Model', selected: [], service: 'Anthropic' })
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
