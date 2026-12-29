import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { I18nContext, type I18n } from '../../../i18n/useI18n.ts'
import type { Focus } from './focus.ts'
import { usePicking } from './usePicking.ts'

test('a click that is answered after Escape selects nothing', async () => {
  const page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, IS_REACT_ACT_ENVIRONMENT: true })
  const line = { handle_hex: 'A1', etype: 'LINE', layer: '0', bbox: [0, 0, 1, 1], parts: [{ etype: 'LINE', layer: '0', bbox: [0, 0, 1, 1], points: [[0, 0], [1, 1]], closed: false }] }
  let answer = () => {}
  globalThis.fetch = () => new Promise((resolve) => (answer = () => resolve(Response.json({ entities: [line], units: null, truncated: false }))))
  let focus: Focus | null = null
  let picking!: ReturnType<typeof usePicking>
  function Page() {
    picking = usePicking({ docId: 'a', sheet: 'Model', hidden: new Set(), notify: () => {}, onFocus: (next) => (focus = typeof next === 'function' ? next(focus) : next) })
    return null
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  act(() => root.render(createElement(I18nContext, { value: {} as I18n }, createElement(Page))))
  const click = () => picking.pickPoint({ x: 0.5, y: 0.5 }, 0.1, { touch: false, shift: false })
  const chosen = () => (focus?.kind === 'entities' ? focus.entities.length : 0)

  await act(async () => {
    const late = click()
    picking.forget()
    answer()
    // True, so the page does not start a selection box there either.
    assert.equal(await late, true)
  })
  assert.equal(picking.status, 'ready')
  assert.equal(chosen(), 0)

  let next!: Promise<boolean>
  act(() => { next = click() })
  assert.equal(picking.status, 'pending')
  await act(async () => {
    answer()
    assert.equal(await next, true)
  })
  assert.equal(picking.status, 'ready')
  for (const pick of [() => picking.pickArea([0, 0, 1, 1], false, { touch: false, shift: false }), () => picking.pickAll([0, 0, 1, 1])]) {
    act(pick)
    assert.equal(picking.status, 'pending')
    await act(async () => answer())
    assert.equal(picking.status, 'ready')
  }
  assert.equal(chosen(), 1)
  act(() => root.unmount())
  page.window.close()
})

test('a reference click reaches the object behind the selection', async () => {
  const page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, IS_REACT_ACT_ENVIRONMENT: true })
  const object = (handle_hex: string, size: number) => {
    const bbox = [0, 0, size, size]
    return { handle_hex, bbox, parts: [{ etype: 'HATCH', layer: '0', bbox, points: [], closed: true }] }
  }
  globalThis.fetch = async () => Response.json({ entities: [object('A1', 1), object('B2', 2)], truncated: false })
  let chosen = ''
  let picking!: ReturnType<typeof usePicking>
  function Page() {
    picking = usePicking({
      docId: 'a', sheet: 'Model', hidden: new Set(), notify: () => {},
      onFocus: (next) => {
        const focus = typeof next === 'function' ? next(null) : next
        if (focus?.kind === 'entities') chosen = focus.entities[0]!.handle_hex
      },
    })
    return null
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  act(() => root.render(createElement(I18nContext, { value: {} as I18n }, createElement(Page))))
  await act(async () => {
    await picking.pickPoint({ x: 0.5, y: 0.5 }, 0.1, { touch: false, shift: false }, new Set(['A1']))
  })
  act(() => root.unmount())
  page.window.close()
  assert.equal(chosen, 'B2')
})

test('forget aborts the active HTTP signal immediately', async () => {
  const page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, IS_REACT_ACT_ENVIRONMENT: true })
  let seenSignal: AbortSignal | undefined
  globalThis.fetch = (_url, init) => {
    seenSignal = init?.signal ?? undefined
    return new Promise(() => {})
  }
  let picking!: ReturnType<typeof usePicking>
  function Page() {
    picking = usePicking({ docId: 'a', sheet: 'Model', hidden: new Set(), notify: () => {}, onFocus: () => {} })
    return null
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  act(() => root.render(createElement(I18nContext, { value: {} as I18n }, createElement(Page))))
  act(() => { picking.pickArea([0, 0, 10, 10], true, { touch: false, shift: false }) })
  assert.equal(seenSignal?.aborted, false)
  act(() => { picking.forget() })
  assert.equal(seenSignal?.aborted, true)
  act(() => root.unmount())
  page.window.close()
})

test('evicted pick scene falls back cleanly to HTTP picking without error toast', async () => {
  const page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, IS_REACT_ACT_ENVIRONMENT: true })
  const line = { handle_hex: 'C3', etype: 'LINE', layer: '0', bbox: [0, 0, 1, 1], parts: [{ etype: 'LINE', layer: '0', bbox: [0, 0, 1, 1], points: [[0, 0], [1, 1]], closed: false }] }
  let fetchedHttp = 0
  let missedScene = 0
  let badToasts = 0
  globalThis.fetch = async () => {
    fetchedHttp += 1
    return Response.json({ entities: [line], units: { name: 'Millimeters', to_meters: 0.001 }, truncated: false })
  }
  let chosen = ''
  let picking!: ReturnType<typeof usePicking>
  function Page() {
    picking = usePicking({
      docId: 'a',
      sheet: 'Model',
      hidden: new Set(),
      pickScene: { docId: 'a', layout: 'Model', key: 'a\0Model\0evicted' },
      onPickSceneMiss: () => { missedScene += 1 },
      notify: (_msg, opts) => { if (opts?.bad) badToasts += 1 },
      onFocus: (next) => {
        const focus = typeof next === 'function' ? next(null) : next
        if (focus?.kind === 'entities') chosen = focus.entities[0]!.handle_hex
      },
    })
    return null
  }
  const root = createRoot(page.window.document.querySelector('#root')!)
  act(() => root.render(createElement(I18nContext, { value: {} as I18n }, createElement(Page))))
  await act(async () => {
    assert.equal(await picking.pickPoint({ x: 0.5, y: 0.5 }, 0.1, { touch: false, shift: false }), true)
  })
  act(() => root.unmount())
  page.window.close()
  assert.equal(missedScene, 1)
  assert.equal(fetchedHttp, 1)
  assert.equal(badToasts, 0)
  assert.equal(chosen, 'C3')
})
