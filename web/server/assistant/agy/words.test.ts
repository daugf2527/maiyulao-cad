import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import type { AddressInfo } from 'node:net'
import { after, test } from 'node:test'
import { toolGuide } from './words.ts'

/** A tool server that never answers. */
const server = createServer(() => {})
await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve))
after(() => {
  server.closeAllConnections()
  server.close()
})
const door = { url: `http://127.0.0.1:${(server.address() as AddressInfo).port}/mcp`, key: 'k', names: ['look' as const] }

test('the wait for the list of tools ends when the answer is stopped', async () => {
  const stop = new AbortController()
  const guide = toolGuide(door, stop.signal)
  setTimeout(() => stop.abort(), 50)
  await assert.rejects(guide, { name: 'AbortError' })
})

test('the wait for the list of tools ends by itself', async () => {
  await assert.rejects(toolGuide(door, new AbortController().signal, 100), { name: 'TimeoutError' })
})
