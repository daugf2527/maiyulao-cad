import assert from 'node:assert/strict'
import { test } from 'node:test'
import { openDoor } from './toolDoor.ts'

test('only a program with the key gets in, and only while the door is open', async () => {
  const uses: string[] = []
  const door = await openDoor([{ name: 'look', description: '', inputSchema: {}, run: async () => String(uses.push('look')) }])
  const key = { authorization: `Bearer ${door.key}` }
  const call = (headers: Record<string, string>, name = 'look', init: RequestInit = {}) =>
    fetch(door.url, { method: 'POST', headers, body: JSON.stringify({ id: 1, method: 'tools/call', params: { name } }), ...init })

  assert.equal(new URL(door.url).hostname, '127.0.0.1')
  for (const headers of [{}, { authorization: 'Bearer x' }, { ...key, origin: 'http://localhost:5173' }, { ...key, 'sec-fetch-site': 'same-origin' }] as Record<string, string>[]) {
    assert.equal((await call(headers)).status, 404)
  }
  assert.equal((await call(key, 'look', { body: 'not json' })).status, 400)
  assert.equal((await fetch(door.url, { headers: key })).status, 405)
  assert.deepEqual(uses, [])
  assert.ok('error' in ((await (await call(key, 'Bash')).json()) as object))
  assert.deepEqual(((await (await call(key)).json()) as { result: object }).result, { content: [{ type: 'text', text: '1' }] })
  door.close()
  await assert.rejects(call(key))
})

test('cancelling a pending permission withdraws only that request even with the stream open', async (t) => {
  const waiting: AbortSignal[] = []
  const door = await openDoor([{
    name: 'permit', waits: true, description: '', inputSchema: {},
    run: (_, gone) => new Promise((resolve) => {
      waiting.push(gone)
      gone.addEventListener('abort', () => resolve('cancelled'))
    }),
  }])
  t.after(door.close)
  const post = (body: object) => fetch(door.url, { method: 'POST', headers: { authorization: `Bearer ${door.key}` }, body: JSON.stringify(body) })
  const call = (id: string | number) => post({ id, method: 'tools/call', params: { name: 'permit' } })
  const first = await call(1)
  await call('1')
  const cancelled = await post({ method: 'notifications/cancelled', params: { requestId: 1 } })
  assert.equal(cancelled.status, 202)
  assert.deepEqual(waiting.map((signal) => signal.aborted), [true, false])
  await first.text()
})
