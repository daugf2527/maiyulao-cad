import assert from 'node:assert/strict'
import { test } from 'node:test'
import { angle, readPoint, straighten } from './points.ts'

const from = { x: 10, y: 10 }

test('a typed length goes toward the pointer', () => {
  assert.deepEqual(readPoint('500', from, { x: 12, y: 10 }), { x: 510, y: 10 })
  assert.deepEqual(readPoint('-5', from, { x: 10, y: 99 }), { x: 10, y: 5 })
  assert.equal(readPoint('500', null, from), null)
  assert.equal(readPoint('500', from, from), null)
})

test('typed points count from the last point, and # is an exact place', () => {
  assert.deepEqual(readPoint('100,-50', from, null), { x: 110, y: -40 })
  assert.deepEqual(readPoint('@1.5,.5', from, null), { x: 11.5, y: 10.5 })
  assert.deepEqual(readPoint('#100,50', from, null), { x: 100, y: 50 })
  assert.deepEqual(readPoint('100,50', null, null), { x: 100, y: 50 })
  assert.equal(readPoint('@100,50', null, null), null)
  const up = readPoint('20<90', from, null)!
  assert.ok(Math.abs(up.x - 10) < 1e-9 && Math.abs(up.y - 30) < 1e-9)
})

test('anything else is not a point', () => {
  for (const text of ['', 'M', '1,', ',', '1,2,3', '1e5', '1<', '--1']) assert.equal(readPoint(text, from, { x: 0, y: 0 }), null, text)
})

test('ortho keeps the longer direction, and angles run against the clock', () => {
  assert.deepEqual(straighten(from, { x: 50, y: 20 }), { x: 50, y: 10 })
  assert.deepEqual(straighten(from, { x: 12, y: -40 }), { x: 10, y: -40 })
  assert.deepEqual([angle(from, { x: 10, y: 20 }), angle(from, { x: 10, y: 0 })], [90, 270])
})
