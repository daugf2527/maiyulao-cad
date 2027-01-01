import assert from 'node:assert/strict'
import { test } from 'node:test'
import { applyTo, flip, grow, shift, turn } from '../../../../shared/matrix.ts'
import { carryView, fitRect, fromScreen, matrixOnScreen, MIN_PINCH_GAP, pinchView, sheetToWorld, toScreen, worldToSheet, zoomAt } from './view.ts'

const sheet = { bbox: [100, -50, 300, 50] as [number, number, number, number], width: 1200, height: 600 }
const close = (a: number, b: number) => assert.ok(Math.abs(a - b) < 1e-6, `${a} is not ${b}`)
test('world and sheet points convert both ways, with Y flipped', () => {
  assert.deepEqual(worldToSheet(sheet, { x: 100, y: 50 }), { x: 0, y: 0 })
  const back = sheetToWorld(sheet, worldToSheet(sheet, { x: 173.2, y: -12.5 }))
  close(back.x, 173.2)
  close(back.y, -12.5)
})

test('zooming keeps the point under the pointer and respects limits', () => {
  const view = { x: 10, y: 20, k: 2 }
  const at = { x: 300, y: 200 }
  const target = fromScreen(view, at)
  const after = toScreen(zoomAt(view, at, 3, [0.1, 100]), target)
  close(after.x, at.x)
  close(after.y, at.y)
  assert.equal(zoomAt(view, at, 1000, [0.1, 5]).k, 5)
})

test('what was between two fingers stays between them', () => {
  const view = { x: 10, y: 20, k: 2 }
  const after = pinchView(view, [{ x: 100, y: 100 }, { x: 200, y: 100 }], [{ x: 150, y: 180 }, { x: 350, y: 180 }], [0.1, 100])
  close(after.k, 4)
  const middle = toScreen(after, fromScreen(view, { x: 150, y: 100 }))
  close(middle.x, 250)
  close(middle.y, 180)
  // Two fingers that start in one place count as the floor apart, like fingers that start nearly there.
  close(pinchView(view, [{ x: 5, y: 5 }, { x: 5, y: 5 }], [{ x: 5, y: 5 }, { x: 6, y: 5 }], [0.1, 100]).k, 4)
  // Opening them wide stops at the limit, and the place between them still follows them.
  const apart = pinchView(view, [{ x: 5, y: 5 }, { x: 5, y: 5 }], [{ x: 5, y: 5 }, { x: 105, y: 5 }], [0.1, 100])
  assert.equal(apart.k, 100)
  const followed = toScreen(apart, fromScreen(view, { x: 5, y: 5 }))
  close(followed.x, 55)
  close(followed.y, 5)
  // Fingers less than a pixel apart still zoom by how much their distance changed.
  close(pinchView(view, [{ x: 5, y: 5 }, { x: 5.5, y: 5 }], [{ x: 5, y: 5 }, { x: 6, y: 5 }], [0.1, 100]).k, 4)
})

test('touches that nearly meet do not zoom by a huge step, and a pinch through them comes back', () => {
  const view = { x: 10, y: 20, k: 2 }
  const wide: [number, number] = [1e-6, 1e6]
  const apart = (d: number): [{ x: number; y: number }, { x: number; y: number }] => [{ x: 50, y: 50 }, { x: 50 + d, y: 50 }]
  assert.equal(MIN_PINCH_GAP, 0.5)
  // Closing to a tenth of a pixel zooms out only as far as the floor, not to a five-hundredth.
  close(pinchView(view, apart(100), apart(0.1), wide).k, (2 * 0.5) / 100)
  // Opening from a tenth of a pixel zooms in by at most the distance over the floor, not by a thousand.
  close(pinchView(view, apart(0.1), apart(100), wide).k, (2 * 100) / 0.5)
  // Below the floor the distance no longer counts, but the place between the touches still follows them.
  const inside = pinchView(view, apart(0.1), [{ x: 80, y: 60 }, { x: 80.3, y: 60 }], wide)
  assert.equal(inside.k, 2)
  const followed = toScreen(inside, fromScreen(view, { x: 50.05, y: 50 }))
  close(followed.x, 80.15)
  close(followed.y, 60)
  // Frame by frame, a pinch that passes through nearly meeting touches ends at the zoom its ends give.
  const frames = [100, 3, 0.4, 0.05, 0.2, 7, 100, 250].map(apart)
  let through = view
  for (let i = 1; i < frames.length; i++) through = pinchView(through, frames[i - 1], frames[i], wide)
  close(through.k, (2 * 250) / 100)
  // Touches that start exactly together zoom as those a hair apart do, with no jump between them,
  // and a pinch through exactly touching fingers still multiplies to its ends.
  for (const end of [0, 0.3, 0.5, 100]) {
    const [exact, hair] = [pinchView(view, apart(0), apart(end), wide), pinchView(view, apart(1e-9), apart(end), wide)]
    close(exact.k, hair.k)
    close(exact.k, (2 * Math.max(end, 0.5)) / 0.5)
  }
  close(pinchView(view, apart(-0), apart(100), wide).k, (2 * 100) / 0.5)
  const touching = [100, 0, 0, 40].map(apart)
  let met = view
  for (let i = 1; i < touching.length; i++) met = pinchView(met, touching[i - 1], touching[i], wide)
  close(met.k, (2 * 40) / 100)
})

test('fit centres the drawing', () => {
  const view = fitRect({ x: 0, y: 0, width: 1200, height: 600 }, { width: 800, height: 800 }, 0)
  const middle = toScreen(view, { x: 600, y: 300 })
  close(middle.x, 400)
  close(middle.y, 400)
})

test('changing version keeps the same place on screen', () => {
  const other = { bbox: [0, -100, 400, 100] as [number, number, number, number], width: 1200, height: 600 }
  const screen = { width: 800, height: 600 }
  const view = { x: 200, y: 100, k: 1.5 }
  const before = toScreen(view, worldToSheet(sheet, { x: 180, y: 10 }))
  const after = toScreen(carryView(sheet, other, view, screen), worldToSheet(other, { x: 180, y: 10 }))
  close(after.x, before.x)
  close(after.y, before.y)
})

test('a change of the drawing moves its picture in the same way', () => {
  const view = { x: 200, y: 100, k: 1.5 }
  const onScreen = (p: { x: number; y: number }) => toScreen(view, worldToSheet(sheet, p))
  const at = { x: 180, y: 10 }
  for (const matrix of [shift([20, -7]), turn([150, 5], 30), grow([120, 0], 2.5), flip([[110, 0], [140, 20]])]) {
    const wanted = onScreen(applyTo(matrix, at))
    const actual = applyTo(matrixOnScreen(sheet, view, matrix), onScreen(at))
    close(actual.x, wanted.x)
    close(actual.y, wanted.y)
  }
})
