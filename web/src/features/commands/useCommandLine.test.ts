import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { useCommandLine } from './useCommandLine.ts'

/** What the page was told to do, such as `run erase` or `other DL`. */
let told: string[] = []
let root: Root
/** Something waits for the person's Enter, such as a draft of the AI. */
let waits = false
let page: JSDOM

function Page() {
  useCommandLine({
    running: false,
    silent: false,
    onRun: (id) => told.push(`run ${id}`),
    onAnswer: () => false,
    onDecide: (isClear) => {
      if (waits) told.push(isClear ? 'decide' : 'not yet')
      return waits
    },
    onEnter: () => told.push('enter'),
    onCancel: () => told.push('cancel'),
    onUnknown: (text, why) => told.push(`${why} ${text}`),
    onDelete: () => {},
    onSelectAll: () => {},
    onAid: () => {},
    onAsk: () => told.push('ask'),
  })
  return null
}

beforeEach(() => {
  page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, Element: page.window.Element, IS_REACT_ACT_ENVIRONMENT: true })
  told = []
  waits = false
  root = createRoot(page.window.document.querySelector('#root')!)
  act(() => root.render(createElement(Page)))
})
afterEach(() => {
  act(() => root.unmount())
  page.window.close()
})

test('the key for the chat starts no command', () => {
  press('/', 'l', 'Enter')
  assert.deepEqual(told, ['ask', 'run line'])
})

test('an open menu and a box with its own keys keep the keyboard', () => {
  const { document, KeyboardEvent } = page.window
  document.body.insertAdjacentHTML('beforeend', '<div data-menu></div><div data-keeps-keys><button></button></div>')
  press('l', 'Enter')
  document.querySelector('[data-menu]')!.remove()
  const button = document.querySelector('[data-keeps-keys] button')!
  for (const key of ['l', 'Enter']) act(() => void button.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })))
  assert.deepEqual(told, [])
})

test('Enter first decides what waits, and then starts the last command again', () => {
  press('l', 'Enter')
  waits = true
  // Space repeats commands all the time, so it is no yes.
  press(' ', 'Enter')
  waits = false
  press('Enter')
  assert.deepEqual(told, ['run line', 'not yet', 'decide', 'run line'])
})

test('an Escape that is held down counts once', () => {
  press('Escape')
  act(() => void page.window.document.body.dispatchEvent(new page.window.KeyboardEvent('keydown', { key: 'Escape', repeat: true, bubbles: true, cancelable: true })))
  assert.deepEqual(told, ['cancel'])
})

/** Presses one key after the other, as a person does over the drawing. */
function press(...keys: string[]) {
  for (const key of keys) act(() => void page.window.document.body.dispatchEvent(new page.window.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })))
}

for (const [label, end] of [['Enter', 'Enter'], ['Space', ' ']] as const) {
  test(`${label} never starts the neighbour of a command that is not here`, () => {
    for (const name of ['ARR', 'DL', 'ER', 'MLE']) press(...name.toLowerCase(), end)
    assert.deepEqual(told, ['other ARR', 'other DL', 'other ER', 'other MLE'])
  })

  test(`${label} starts the commands with names close to those`, () => {
    for (const name of ['AR', 'ARRAY', 'DLI', 'DAL', 'DR', 'DRAWORDER', 'DRA', 'E', 'ERA', 'MLD', 'ML']) press(...name.toLowerCase(), end)
    assert.deepEqual(told, ['run array', 'run array', 'run dimLinear', 'run dimAligned', 'run drawOrder', 'run drawOrder', 'run dimRadius', 'run erase', 'run erase', 'run leader', 'run leader'])
  })
}
