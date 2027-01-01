import assert from 'node:assert/strict'
import { test } from 'node:test'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { JSDOM } from 'jsdom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { queries } from '../../lib/queries.ts'
import { useSheet } from './useSheet.ts'

test('the first selection and snaps can load while the picture is still on its way', (t) => {
  const page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, IS_REACT_ACT_ENVIRONMENT: true })
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } })
  const doc = { id: 'main', name: 'drawing.dwg', bytes: 10 }
  client.setQueryData(['inspect', doc.id, 'auto'], { inspect: { active_layout: 'ISO A1' } })
  const asked: string[] = []
  t.mock.method(globalThis, 'fetch', (url: string) => {
    asked.push(url)
    return new Promise(() => {})
  })
  function Sheet() {
    useSheet({ doc, before: null, theme: 'light', showBefore: false })
    return null
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  try {
    act(() => root.render(createElement(QueryClientProvider, { client }, createElement(Sheet))))
    assert.ok(asked.includes('/api/docs/main/drawing.svg?layout=ISO+A1&theme=light'))
    assert.ok(asked.includes('/api/docs/main/snap.bin?layout=ISO+A1'))
  } finally {
    act(() => root.unmount())
    client.clear()
    page.window.close()
  }
})

test('a large drawing that a worker paints counts as a picture too', async (t) => {
  const page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, IS_REACT_ACT_ENVIRONMENT: true, Worker: class {}, OffscreenCanvas: class {} })
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } })
  const doc = { id: 'main', name: 'drawing.dwg', bytes: 10 }
  t.mock.method(globalThis, 'fetch', () => new Promise(() => {}))
  client.setQueryData(['inspect', doc.id, 'auto'], { inspect: { active_layout: 'Model' } })
  let sheet: ReturnType<typeof useSheet>
  function Sheet() {
    sheet = useSheet({ doc, before: null, theme: 'light', showBefore: false })
    return null
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  try {
    act(() => root.render(createElement(QueryClientProvider, { client }, createElement(Sheet))))
    assert.equal(sheet!.hasPicture, false)
    const drawing = { svg: '', binary: {}, elements: 20_000, bbox: [0, 0, 1, 1], width: 1, height: 1 }
    await act(async () => {
      client.setQueryData(queries.drawing(doc.id, 'Model', 'light', true).queryKey, drawing as never)
      await new Promise((resolve) => setTimeout(resolve, 5))
    })
    assert.deepEqual([sheet!.svg, sheet!.hasPicture], [null, true])
  } finally {
    act(() => root.unmount())
    client.clear()
    page.window.close()
    Reflect.deleteProperty(globalThis, 'Worker')
    Reflect.deleteProperty(globalThis, 'OffscreenCanvas')
  }
})
