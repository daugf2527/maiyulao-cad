import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { useCommandLine } from './useCommandLine.ts'

/** What the page was told to do, such as `run erase` or `other DR`. */
let told: string[] = []
let root: Root
let page: JSDOM

function Page() {
  useCommandLine({
    running: false,
    silent: false,
    onRun: (id) => told.push(`run ${id}`),
    onAnswer: () => false,
    onEnter: () => told.push('enter'),
    onCancel: () => told.push('cancel'),
    onUnknown: (text, why) => told.push(`${why} ${text}`),
    onDelete: () => {},
    onSelectAll: () => {},
    onAid: () => {},
  })
  return null
}

beforeEach(() => {
  page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, Element: page.window.Element, IS_REACT_ACT_ENVIRONMENT: true })
  told = []
  root = createRoot(page.window.document.querySelector('#root')!)
  act(() => root.render(createElement(Page)))
})
afterEach(() => {
  act(() => root.unmount())
  page.window.close()
})

/** Presses one key after the other, as a person does over the drawing. */
function press(...keys: string[]) {
  for (const key of keys) act(() => void page.window.document.body.dispatchEvent(new page.window.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })))
}

for (const [label, end] of [['Enter', 'Enter'], ['Space', ' ']] as const) {
  test(`${label} never starts the neighbour of a command that is not here`, () => {
    for (const name of ['ARR', 'DL', 'DR', 'ER', 'MLE']) press(...name.toLowerCase(), end)
    assert.deepEqual(told, ['other ARR', 'other DL', 'other DR', 'other ER', 'other MLE'])
  })

  test(`${label} starts the commands with names close to those`, () => {
    for (const name of ['AR', 'ARRAY', 'DLI', 'DAL', 'DRA', 'E', 'ERA', 'MLD', 'ML']) press(...name.toLowerCase(), end)
    assert.deepEqual(told, ['run array', 'run array', 'run dimLinear', 'run dimAligned', 'run dimRadius', 'run erase', 'run erase', 'run leader', 'run leader'])
  })
}
