import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import { keepPress } from './keepPress.ts'

const PRESS = ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']

test('one whole press stays away from the page, and the next one arrives', () => {
  const { window } = new JSDOM('<main></main>')
  Object.assign(globalThis, { window })
  const { document } = window
  const main = document.querySelector('main')!
  const seen: string[] = []
  for (const type of PRESS) main.addEventListener(type, () => seen.push(type))
  const press = () => PRESS.forEach((type) => main.dispatchEvent(new window.Event(type, { bubbles: true })))

  document.addEventListener('pointerdown', keepPress, { capture: true, once: true })
  press()
  assert.deepEqual(seen, [])
  press()
  assert.deepEqual(seen, PRESS)
})

test('a click that comes later, without a press, is not kept', async () => {
  const { window } = new JSDOM('<main></main>')
  Object.assign(globalThis, { window })
  const main = window.document.querySelector('main')!
  let clicks = 0
  main.addEventListener('click', () => clicks++)
  main.addEventListener('pointerdown', keepPress)
  main.dispatchEvent(new window.Event('pointerdown', { bubbles: true }))
  main.dispatchEvent(new window.Event('pointerup', { bubbles: true }))
  await new Promise((resolve) => setTimeout(resolve, 150))
  main.click()
  assert.equal(clicks, 1)
})
