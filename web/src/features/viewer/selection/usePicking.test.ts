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

  const late = click()
  picking.forget()
  answer()
  // True, so the page does not start a selection box there either.
  assert.equal(await late, true)
  assert.equal(chosen(), 0)

  const next = click()
  answer()
  assert.equal(await next, true)
  assert.equal(chosen(), 1)
  act(() => root.unmount())
  page.window.close()
})
