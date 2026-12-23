import assert from 'node:assert/strict'
import { test } from 'node:test'
import { applyTo, flip, grow, shift, turn } from '../../../../shared/matrix.ts'
import { carryView, fitRect, fromScreen, matrixOnScreen, sheetToWorld, toScreen, worldToSheet, zoomAt } from './view.ts'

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
