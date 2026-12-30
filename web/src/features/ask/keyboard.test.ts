import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import { lendKeyboard } from './keyboard.ts'

test('the chat has the keyboard only after a button in it went away, and a click gives it back to the drawing', () => {
  const { window } = new JSDOM('<div id="log"><p></p></div><input>')
  const { document } = window
  Object.assign(globalThis, { document })
  const [log, input] = [document.querySelector<HTMLElement>('#log')!, document.querySelector('input')!]
  const click = () => log.firstElementChild!.dispatchEvent(new window.Event('pointerdown', { bubbles: true }))
  assert.equal(log.tabIndex, -1)
  assert.ok(!log.hasAttribute('tabindex'), 'a click does not focus it')
  lendKeyboard(log)
  assert.equal(document.activeElement, log)
  click()
  assert.equal(document.activeElement, document.body)
  assert.ok(!log.hasAttribute('tabindex'))
  input.focus()
  lendKeyboard(log)
  assert.equal(document.activeElement, input, 'it takes nothing away')
})
