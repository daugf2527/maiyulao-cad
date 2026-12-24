import assert from 'node:assert/strict'
import { after, test } from 'node:test'
import { MAX_NOTES, MAX_POINTS, MAX_TARGETS } from '../shared/types.ts'
import { app } from './app.ts'
import { cleanUp } from './documents/store.ts'

const headers = { host: 'localhost:5173', 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' }
const from = (remoteAddress: string) => ({ incoming: { socket: { remoteAddress } } })
const ask = (path: string, init: RequestInit = {}, address = '127.0.0.1') =>
  app.request(`http://localhost:5173/api${path}`, { headers, ...init }, from(address))
const codeOf = async (answer: Response) => ((await answer.json()) as { code: string }).code

const post = (path: string, body: RequestInit['body'], more: Record<string, string> = {}) =>
  ask(path, { method: 'POST', headers: { ...headers, ...more }, body, duplex: 'half' } as RequestInit)
async function openPlan() {
  return ((await (await post('/docs?name=plan.dxf', '0\nEOF\n')).json()) as { id: string }).id
}

after(cleanUp)

test('the browser may not guess the type of any answer', async () => {
  const answers = [await ask('/samples'), await ask('/docs/none/inspect'), await ask('/nowhere'), await ask('/samples', { headers: {} })]
  assert.deepEqual(answers.map(({ status }) => status), [200, 422, 404, 403])
  for (const answer of answers) assert.equal(answer.headers.get('x-content-type-options'), 'nosniff')
})

test('another computer gets nothing', async () => {
  assert.equal(await codeOf(await ask('/samples', {}, '192.168.1.20')), 'FORBIDDEN')
})

test('names that no drawing can have never reach the CLI', async () => {
  const id = await openPlan()
  const long = 'x'.repeat(256)
  for (const bad of ['', '%20', long, 'a%00b', 'a%0Ab']) {
    assert.equal(await codeOf(await ask(`/docs/${id}/inspect?layout=${bad}`)), 'BAD_NAME', bad)
    assert.equal(await codeOf(await ask(`/docs/${id}/instances?layout=Model&block=${bad}`)), 'BAD_NAME', bad)
  }
  assert.equal(await codeOf(await ask(`/docs/${id}/instances?layout=Model`)), 'BAD_NAME')
  for (const layout of ['', long, 5, null, ['Model']]) {
    const answer = await ask(`/docs/${id}/export`, { method: 'POST', body: JSON.stringify({ kind: 'drawing', layout }) })
    // Without a layout the CLI chooses one.
    if (layout === null) assert.equal(answer.status, 200)
    else assert.equal(await codeOf(answer), 'BAD_NAME', String(layout))
  }
  const real = await ask(`/docs/${id}/export`, { method: 'POST', body: JSON.stringify({ kind: 'drawing', layout: '布局 1 (A-1)' }) })
  assert.equal(real.status, 200)
})

const MB = 1024 * 1024
/** A body that never ends, and counts how much of it was read. */
function endless() {
  const sent = { bytes: 0 }
  const body = new ReadableStream<Uint8Array>({
    pull(controller) {
      sent.bytes += 4 * MB
      controller.enqueue(new Uint8Array(4 * MB))
    },
  })
  return { sent, body }
}

test('an upload stops at the limit, whatever its length says', async () => {
  for (const length of [undefined, '10', 'abc', '-1', '1e3']) {
    const { sent, body } = endless()
    const answer = await post('/docs?name=big.dwg', body, length === undefined ? {} : { 'content-length': length })
    assert.equal(await codeOf(answer), 'FILE_TOO_BIG', length)
    assert.ok(sent.bytes < 320 * MB, String(sent.bytes))
  }
})

test('an upload that cannot be used is not read at all', async () => {
  for (const [name, length, code] of [['notes.txt', '10', 'UNSUPPORTED_FILE'], ['big.dwg', String(301 * MB), 'FILE_TOO_BIG']] as const) {
    const { sent, body } = endless()
    assert.equal(await codeOf(await post(`/docs?name=${name}`, body, { 'content-length': length })), code)
    // The stream itself prepares one piece before anybody asks.
    assert.ok(sent.bytes <= 4 * MB, String(sent.bytes))
  }
})

test('a body must be one JSON object that is not too big', async () => {
  const id = await openPlan()
  for (const path of [`/docs/${id}/edit`, `/docs/${id}/export`]) {
    for (const bad of ['null', '[]', '5', '"text"', '{', '']) assert.equal(await codeOf(await post(path, bad)), 'BAD_REQUEST', bad)
    const { sent, body } = endless()
    assert.equal(await codeOf(await post(path, body)), 'REQUEST_TOO_BIG')
    assert.ok(sent.bytes <= 16 * MB, String(sent.bytes))
  }
})

test('lists have a limit', async () => {
  const id = await openPlan()
  const notes = Array.from({ length: MAX_NOTES + 1 }, () => ({ x: 0, y: 0, message: 'x' }))
  assert.equal(await codeOf(await post(`/docs/${id}/export`, JSON.stringify({ kind: 'notes-dwg', notes }))), 'TOO_MANY_NOTES')

  const edit = async (action: object, targets: object[] = []) => codeOf(await post(`/docs/${id}/edit`, JSON.stringify({ action, targets })))
  const line = { handle_hex: '1F', etype: 'LINE' }
  const points = Array.from({ length: MAX_POINTS + 1 }, (_, i) => [i, 0])
  const polyline = { type: 'polyline', points, bulges: points.map(() => 0), closed: false }
  assert.equal(await edit({ op: 'add', layer: '0', shapes: [polyline] }), 'BAD_EDIT')
  assert.equal(await edit({ op: 'delete' }, Array.from({ length: MAX_TARGETS + 1 }, () => line)), 'EDIT_TOO_MANY')
  const cuts = Array.from({ length: MAX_TARGETS + 1 }, () => ({ op: 'delete', handle_hex: '1F' }))
  assert.equal(await edit({ op: 'cuts', cuts }, [line]), 'EDIT_TOO_MANY')
})
