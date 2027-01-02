import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement } from 'react'
import type { Root } from 'react-dom/client'
import { useTyping } from './useTyping.ts'

const page = new JSDOM('<div id="root"></div><button id="line"></button><button id="x" data-cancels></button><input id="panel">')
Object.assign(globalThis, { window: page.window, document: page.window.document, Element: page.window.Element, Node: page.window.Node, AbortController: page.window.AbortController, IS_REACT_ACT_ENVIRONMENT: true })
// React looks for a page once, when it is loaded.
const { createRoot } = await import('react-dom/client')
let root: Root
let finished: string[]
let refused: string[]
/** What the drawing below the box was told. */
let pressed: number
let earlier: boolean
let waits: boolean

function Box() {
  const { box } = useTyping<HTMLTextAreaElement>({ earlier, onFinish: (text) => (finished.push(text), !waits), onRefused: (why) => refused.push(why) })
  return createElement('div', { id: 'drawing', onPointerDown: () => (pressed += 1) }, createElement('textarea', box))
}
const find = <T extends HTMLElement>(selector: string) => page.window.document.querySelector<T>(selector)!
const box = () => find<HTMLTextAreaElement>('textarea')

beforeEach(() => {
  ;[finished, refused, pressed, earlier, waits] = [[], [], 0, false, false]
  root = createRoot(find('#root'))
  act(() => root.render(createElement(Box, { key: String(earlier) })))
  act(() => box().focus())
})
afterEach(() => act(() => root.unmount()))

/** Puts this in the box where the caret is, as typing or pasting does. */
function insert(text: string, at = box().value.length) {
  const { value } = box()
  // React only sees a change that did not go through its own setter.
  Object.getOwnPropertyDescriptor(page.window.HTMLTextAreaElement.prototype, 'value')!.set!.call(box(), value.slice(0, at) + text + value.slice(at))
  box().setSelectionRange(at + text.length, at + text.length)
  act(() => void box().dispatchEvent(new page.window.Event('input', { bubbles: true })))
}
function send(target: string, type: string, { button = 0, pointerType = 'mouse' } = {}) {
  const event = Object.assign(new page.window.MouseEvent(type, { bubbles: true, cancelable: true, button }), { pointerType })
  act(() => void find(target).dispatchEvent(event))
  return event
}

test('a full line refuses more letters and keeps its end and the caret', () => {
  insert(`${'a'.repeat(254)}Z`)
  insert('XY', 3)
  assert.equal(box().value, `${'a'.repeat(254)}Z`)
  assert.equal(box().selectionStart, 3)
  assert.deepEqual(refused, ['line'])
})

test('the caret stays behind a pasted text with a tab', () => {
  insert('one two')
  insert('A\tB', 3)
  assert.equal(box().value, 'oneA B two')
  assert.equal(box().selectionStart, 6)
})

test('the tap that opened the box does not take the focus away again', () => {
  // A touch screen sends the mouse events only after the finger is up.
  assert.equal(send('#drawing', 'mousedown').defaultPrevented, true)
  insert('a')
  send('#drawing', 'pointerdown')
  assert.equal(send('#drawing', 'mousedown').defaultPrevented, false)
})

test('a double click that opened the box does not close it again', (t) => {
  assert.equal(send('#drawing', 'pointerdown').defaultPrevented, false)
  assert.equal(send('#drawing', 'mousedown').defaultPrevented, true)
  assert.deepEqual([finished, pressed], [[], 0])
  // Later it is a click beside the box, which ends it.
  const late = performance.now() + 1000
  t.mock.method(performance, 'now', () => late)
  send('#drawing', 'pointerdown')
  assert.deepEqual(finished, [''])
})

test('right after the box opened, a finger still moves the drawing, and other buttons still work', () => {
  send('#drawing', 'pointerdown', { pointerType: 'touch' })
  assert.deepEqual([finished, pressed], [[], 1])
  assert.equal(send('#drawing', 'mousedown').defaultPrevented, true)
  send('#drawing', 'pointerdown', { button: 2 })
  assert.deepEqual([finished, pressed], [[], 2])
  send('#line', 'pointerdown')
  assert.deepEqual(finished, [''])
})

test('a finger beside the box does not end the text before it is up', () => {
  insert('kept')
  send('#drawing', 'pointerdown', { pointerType: 'touch' })
  assert.deepEqual([finished, pressed], [[], 1])
})

test('a click beside the box keeps the text and does nothing else', () => {
  insert('kept')
  send('#drawing', 'pointerdown')
  act(() => box().blur())
  assert.deepEqual([finished, pressed], [['kept'], 0])
})

test('a button keeps the text first, but not the one that cancels', () => {
  insert('kept')
  send('#x', 'pointerdown')
  assert.deepEqual(finished, [])
  send('#line', 'pointerdown')
  assert.deepEqual(finished, ['kept'])
})

test('another window does not end the text, and another field does', () => {
  insert('kept')
  // The box is still the active one when the whole window loses the focus.
  act(() => void box().dispatchEvent(new page.window.FocusEvent('focusout', { bubbles: true })))
  assert.deepEqual(finished, [])
  act(() => find('#panel').focus())
  assert.deepEqual(finished, ['kept'])
})

test('a file that is dragged onto the page and closing the tab do not lose the text', () => {
  const leave = () => {
    const event = new page.window.Event('beforeunload', { cancelable: true })
    page.window.dispatchEvent(event)
    return event.defaultPrevented
  }
  assert.equal(leave(), false)
  insert('kept')
  assert.equal(leave(), true)
  const drag = (type: string) => {
    const event = Object.assign(new page.window.Event('dragenter', { bubbles: true }), { dataTransfer: { types: [type] } })
    act(() => void box().dispatchEvent(event))
  }
  // Part of the text is dragged to another place in it.
  drag('text/plain')
  assert.deepEqual(finished, [])
  drag('Files')
  assert.deepEqual(finished, ['kept'])
})

test('closing the tab asks while earlier lines are not in the drawing yet', () => {
  earlier = true
  act(() => root.render(createElement(Box, { key: String(earlier) })))
  const event = new page.window.Event('beforeunload', { cancelable: true })
  page.window.dispatchEvent(event)
  assert.equal(event.defaultPrevented, true)
})

test('a letter too many never gets in, so undo in the box still works', () => {
  const type = (data: string) => {
    const event = new page.window.InputEvent('beforeinput', { data, inputType: 'insertText', bubbles: true, cancelable: true })
    act(() => void box().dispatchEvent(event))
    return event.defaultPrevented
  }
  insert('a'.repeat(254))
  // Dictation can send many at once. What fits gets in, and `clean` takes the rest.
  assert.equal(type('bcd'), false)
  insert('b')
  assert.equal(type('c'), true)
  assert.deepEqual(refused, ['line'])
  // It takes the place of what is selected.
  box().setSelectionRange(0, 1)
  assert.equal(type('c'), false)
})

test('a text that has to wait can be finished again, and only once more', () => {
  waits = true
  insert('Room')
  send('#line', 'pointerdown')
  waits = false
  send('#line', 'pointerdown')
  send('#line', 'pointerdown')
  assert.deepEqual(finished, ['Room', 'Room'])
})
