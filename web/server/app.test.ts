import assert from 'node:assert/strict'
import { after, test } from 'node:test'
import { app } from './app.ts'
import { cleanUp } from './documents/store.ts'

const headers = { host: 'localhost:5173', 'x-maiyulao-client': 'web' }
const from = (remoteAddress: string) => ({ incoming: { socket: { remoteAddress } } })
const ask = (path: string, init: RequestInit = {}, address = '127.0.0.1') =>
  app.request(`http://localhost:5173/api${path}`, { headers, ...init }, from(address))
const codeOf = async (answer: Response) => ((await answer.json()) as { code: string }).code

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
  const opened = await ask('/docs?name=plan.dxf', { method: 'POST', body: '0\nEOF\n' })
  const { id } = (await opened.json()) as { id: string }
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
