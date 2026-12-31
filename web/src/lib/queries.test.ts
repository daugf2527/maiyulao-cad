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
  assert.equal(asked.at(-1), '/api/docs/first/drawing.svg?layout=ISO+A1&theme=light')
  await client.fetchQuery(queries.drawing('first', 'ISO A1', 'dark'))
  assert.equal(asked.at(-1), '/api/docs/first/drawing.svg?layout=ISO+A1&theme=dark')

  await inspectOpening(client, 'second', 'light')
  await client.fetchQuery(queries.drawing('second', 'ISO A1', 'light'))
  assert.equal(asked.at(-1), '/api/docs/second/drawing.svg?layout=ISO+A1&theme=light')

  await inspectOpening(client, 'before')
  assert.equal(asked.filter((url) => url.includes('/before/')).length, 1)
})

test('drawing.svg parses X-Cad-Can-Order, X-Cad-Unseen, and elements=0 and falls back on 404', async (t) => {
  const { api } = await import('./api.ts')
  const asked: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string) => {
    asked.push(url)
    if (url.includes('/docs/svgdoc/drawing.svg?')) {
      return new Response('<svg/>', {
        status: 200,
        headers: {
          'content-type': 'image/svg+xml; charset=utf-8',
          'x-cad-layout': 'Model',
          'x-cad-width': '1200',
          'x-cad-height': '720',
          'x-cad-elements': '0',
          'x-cad-bbox': '0,0,20000,12000',
          'x-cad-can-order': '1',
          'x-cad-unseen': '1',
        },
      })
    }
    if (url.includes('/docs/legacy/drawing.svg?')) return new Response('not found', { status: 404 })
    if (url.includes('/docs/legacy/drawing?')) {
      return Response.json({ layout: 'Model', width: 1200, height: 800, bbox: [0, 0, 10, 10], elements: 1, svg: '<svg/>' })
    }
    return new Response(null, { status: 404 })
  })
  const blankUnseen = await api.drawing('svgdoc', 'Model', 'dark', new AbortController().signal)
  assert.equal(blankUnseen.elements, 0)
  assert.equal(blankUnseen.canOrder, true)
  assert.equal(blankUnseen.unseen, true)

  const legacy = await api.drawing('legacy', 'Model', 'light', new AbortController().signal)
  assert.equal(legacy.elements, 1)
  assert.deepEqual(asked.slice(-2), [
    '/api/docs/legacy/drawing.svg?layout=Model&theme=light',
    '/api/docs/legacy/drawing?layout=Model&theme=light',
  ])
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
