import assert from 'node:assert/strict'
import { test } from 'node:test'
import { QueryClient } from '@tanstack/react-query'
import { inspectOpening, queries } from './queries.ts'

test('open starts both reads together and only reuses a picture of the right sheet and theme', async (t) => {
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } })
  t.after(() => client.clear())
  const asked: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string) => {
    asked.push(url)
    if (url.includes('/inspect')) return Response.json({ inspect: { active_layout: 'ISO A1' } })
    const layout = new URL(url, 'http://localhost').searchParams.get('layout')
    return Response.json({ layout: layout === 'auto' && url.includes('/second/') ? 'Model' : 'ISO A1' })
  })
  const opening = inspectOpening(client, 'first', 'light')
  assert.equal(asked.length, 2)
  await opening
  await client.fetchQuery(queries.drawing('first', 'ISO A1', 'light'))
  assert.equal(asked.length, 2)
  // Retry after SVG validation failed must read a new picture.
  await client.fetchQuery({ ...queries.drawing('first', 'ISO A1', 'light'), staleTime: 0 })
  assert.equal(asked.at(-1), '/api/docs/first/drawing?layout=ISO+A1&theme=light')
  await client.fetchQuery(queries.drawing('first', 'ISO A1', 'dark'))
  assert.equal(asked.at(-1), '/api/docs/first/drawing?layout=ISO+A1&theme=dark')

  await inspectOpening(client, 'second', 'light')
  await client.fetchQuery(queries.drawing('second', 'ISO A1', 'light'))
  assert.equal(asked.at(-1), '/api/docs/second/drawing?layout=ISO+A1&theme=light')

  await inspectOpening(client, 'before')
  assert.equal(asked.filter((url) => url.includes('/before/')).length, 1)
})

test('a failed inspection stops the pending picture', async (t) => {
  const client = new QueryClient()
  t.after(() => client.clear())
  let render: AbortSignal | null | undefined
  t.mock.method(globalThis, 'fetch', (url: string, init: RequestInit) => {
    if (url.includes('/inspect')) return Promise.resolve(Response.json({ code: 'BAD_FILE', message: 'Broken' }, { status: 422 }))
    render = init.signal
    return new Promise(() => {})
  })
  await assert.rejects(inspectOpening(client, 'broken', 'light'), { code: 'BAD_FILE' })
  assert.equal(render?.aborted, true)
})

for (const change of ['leave', 'switch theme before mounting']) {
  test(`cancel the pending automatic picture when we ${change}`, async (t) => {
    const client = new QueryClient()
    t.after(() => client.clear())
    const renders: AbortSignal[] = []
    t.mock.method(globalThis, 'fetch', (url: string, init: RequestInit) => {
      if (url.includes('/inspect')) return Promise.resolve(Response.json({ inspect: { active_layout: 'Model' } }))
      if (url.includes('theme=dark')) return Promise.resolve(Response.json({ layout: 'Model' }))
      renders.push(init.signal!)
      return new Promise(() => {})
    })
    await inspectOpening(client, 'large', 'light')
    if (change === 'leave') {
      const sheet = queries.drawing('large', 'Model', 'light')
      const pending = client.prefetchQuery(sheet)
      await client.cancelQueries({ queryKey: sheet.queryKey })
      await pending
    } else {
      await client.fetchQuery(queries.drawing('large', 'Model', 'dark'))
    }
    assert.equal(renders[0]?.aborted, true)
    assert.equal(renders.length, 1)
  })
}
