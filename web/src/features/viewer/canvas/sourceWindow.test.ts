import assert from 'node:assert/strict'
import { test } from 'node:test'
import { applyTo, flip, grow, invert, shift, turn, type Matrix } from '../../../../shared/matrix.ts'
import { sourceWindow } from './sourceWindow.ts'
import { fromScreen, matrixOnScreen, toScreen, type View } from './view.ts'

const close = (a: number, b: number) => assert.ok(Math.abs(a - b) < 1e-6, `${a} is not ${b}`)
const sheet = { bbox: [100, -50, 300, 50] as [number, number, number, number], width: 1200, height: 600 }
const view: View = { x: 200, y: 100, k: 1.5 }
const screen = { width: 800, height: 600 }
const moves: Matrix[] = [shift([4000, -700]), turn([150, 5], 30), turn([900, 5], 90), flip([[110, 0], [140, 20]])]

test('putting a change back gives the same place', () => {
  for (const move of moves) {
    const back = applyTo(invert(move)!, applyTo(move, { x: 12, y: -34 }))
    close(back.x, 12)
    close(back.y, -34)
  }
})

test('putting a change back works for a very small or very large change too', () => {
  // About the origin, so that the shift does not lose the place to rounding before it is put back.
  for (const move of [grow([0, 0], 1e-9), grow([0, 0], 1e9), [1e-150, 0, 0, 1e-150, 0, 0] as Matrix]) {
    const back = invert(move)
    assert.ok(back, `${move} can be put back`)
    const place = applyTo(move, { x: 12, y: -34 })
    const again = applyTo(back, place)
    close(again.x, 12)
    close(again.y, -34)
  }
})

test('a change that squeezes everything onto a line or a point cannot be put back', () => {
  // The second column is three times the first, but rounding leaves 2.8e-17 instead of 0 when they are multiplied out.
  const line: Matrix = [0.1, 0.7, 0.3, 2.1, 5, 5]
  for (const move of [grow([150, 5], 0), [1, 2, 2, 4, 0, 0] as Matrix, line, [0, 0, 0, 0, 7, 8] as Matrix]) {
    assert.equal(invert(move), null, `${move}`)
  }
  for (const move of [[Number.NaN, 0, 0, 1, 0, 0], [Infinity, 0, 0, 1, 0, 0], [1, 0, 0, 1, Infinity, 0]] as Matrix[]) {
    assert.equal(invert(move), null, `${move}`)
  }
})

test('a move that squeezes everything onto a point paints what the screen shows, with nothing endless in it', () => {
  const part = sourceWindow(view, screen, matrixOnScreen(sheet, view, grow([200, 0], 0)))
  assert.deepEqual(part, { view, size: screen })
})

test('without a move, the part to paint is what the screen shows', () => {
  assert.deepEqual(sourceWindow(view, screen), { view, size: screen })
})

test('everything that a move brings on screen is in the part to paint', () => {
  for (const move of moves) {
    const onScreen = matrixOnScreen(sheet, view, move)
    const part = sourceWindow(view, screen, onScreen)
    assert.equal(part.view.k, view.k)
    for (const place of [{ x: 0, y: 0 }, { x: 800, y: 0 }, { x: 400, y: 300 }, { x: 0, y: 600 }, { x: 800, y: 600 }]) {
      // Where the object at this place of the screen came from.
      const from = toScreen(part.view, fromScreen(view, applyTo(invert(onScreen)!, place)))
      assert.ok(from.x > -1e-6 && from.y > -1e-6 && from.x < part.size.width + 1e-6 && from.y < part.size.height + 1e-6, `${JSON.stringify(from)} is not in the part`)
    }
  }
})

test('a plain move needs no larger picture', () => {
  const { size } = sourceWindow(view, screen, matrixOnScreen(sheet, view, shift([4000, -700])))
  close(size.width, 800)
  close(size.height, 600)
})
