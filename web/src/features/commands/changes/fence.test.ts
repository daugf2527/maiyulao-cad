import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Cut } from '../../../../shared/types.ts'
import { ringOf } from '../../../lib/shapes.ts'
import { cutAll } from './fence.ts'
import { commandOn } from './testing.ts'

const { finder } = commandOn({
  H: ['LINE', false, [{ a: [0, 0], b: [100, 0] }]],
  V1: ['LINE', false, [{ a: [20, -10], b: [20, 10] }]],
  V2: ['LINE', false, [{ a: [40, -10], b: [40, 10] }]],
  V3: ['LINE', false, [{ a: [60, -10], b: [60, 10] }]],
  C: ['CIRCLE', true, [{ center: [200, 0], radius: 10, start: 0, sweep: 2 * Math.PI }]],
  D: ['LINE', false, [{ a: [180, 0], b: [220, 0] }]],
  BOX: ['LWPOLYLINE', true, ringOf([[300, 0], [340, 0], [340, 40], [300, 40]], [], true)],
  W: ['LINE', false, [{ a: [400, -50], b: [400, 50] }]],
  E1: ['LINE', false, [{ a: [350, 10], b: [390, 10] }]],
  E2: ['LINE', false, [{ a: [350, 20], b: [390, 20] }]],
})
/** Drags from one point to the next. */
function drag(kind: 'trim' | 'extend', ...points: [number, number][]) {
  const crossed = points.slice(1).flatMap(([x, y], i) => finder.crossedBy({ x: points[i]![0], y: points[i]![1] }, { x, y }))
  return cutAll(kind, crossed, finder)
}
const cuts = (...args: Parameters<typeof drag>): Cut[] => {
  const action = drag(...args)?.action
  return action?.op === 'cuts' ? action.cuts : []
}

/** Where each cut starts and stops, next to the object. An end that goes has only one such place. */
const places = (all: Cut[]) =>
  all.map((cut) => {
    if (cut.op === 'break') return [cut.handle_hex, cut.at, cut.to]
    return cut.op === 'trim' ? [cut.handle_hex, [0, 1].map((i) => Number(((cut.across[0][i]! + cut.across[1][i]!) / 2).toFixed(6)))] : [cut.handle_hex]
  })

test('trims every line that was dragged over, once', () => {
  assert.deepEqual(places(cuts('trim', [10, 5], [70, 5])).sort(), [['V1', [20, 0]], ['V2', [40, 0]], ['V3', [60, 0]]])
  assert.deepEqual(cuts('trim', [10, 5], [30, 5], [10, 6]).length, 1)
})

test('cuts one line in two places, the last piece first', () => {
  const onH = (...points: [number, number][]) => places(cuts('trim', ...points)).filter(([handle]) => handle === 'H')
  assert.deepEqual(onH([30, 5], [30, -5], [90, -5], [90, 5]), [['H', [60, 0]], ['H', [20, 0], [40, 0]]])
  // Pieces that touch are taken away as one.
  assert.deepEqual(onH([30, 5], [30, -5], [50, -5], [50, 5]), [['H', [20, 0], [60, 0]]])
})

test('takes away everything that the preview shows, also when one line crosses twice', () => {
  const round = commandOn({
    L: ['LINE', false, [{ a: [0, 0], b: [100, 0] }]],
    C: ['CIRCLE', true, [{ center: [40, 0], radius: 20, start: 0, sweep: 2 * Math.PI }]],
    W: ['LINE', false, [{ a: [80, -10], b: [80, 10] }]],
  }).finder
  const crossed = [50, 70].flatMap((x) => round.crossedBy({ x, y: 1 }, { x, y: -1 }))
  const edit = cutAll('trim', crossed, round)!
  assert.ok(edit.action.op === 'cuts')
  assert.deepEqual(places(edit.action.cuts), [['L', [20, 0], [80, 0]]])
})

test('a cut in a corner goes between both edges', () => {
  const corner = commandOn({
    P: ['LWPOLYLINE', false, ringOf([[0, 0], [10, 0], [10, 10], [20, 10]], [], false)],
    T: ['LINE', false, [{ a: [5, 5], b: [15, -5] }]],
  }).finder
  const edit = cutAll('trim', corner.crossedBy({ x: 4, y: 1 }, { x: 4, y: -1 }), corner)!
  assert.ok(edit.action.op === 'cuts' && edit.action.cuts[0]?.op === 'trim')
  const [[ax, ay], [bx, by]] = edit.action.cuts[0].across
  assert.ok(Math.abs((ax + bx) / 2 - 10) < 1e-9 && (bx - ax) * (by - ay) < 0)
})

test('takes a line away when nothing crosses it, or when all its pieces go', () => {
  assert.deepEqual(cuts('trim', [310, -5], [310, 5]), [{ op: 'delete', handle_hex: 'BOX' }])
  assert.deepEqual(cuts('trim', [200, 5], [200, 15]).map(({ op }) => op), ['break'])
  assert.deepEqual(cuts('trim', [205, 15], [205, 5], [203, -5], [205, -15]).find(({ handle_hex }) => handle_hex === 'C'), { op: 'delete', handle_hex: 'C' })
})

test('extends every line to the next one, and does nothing where there is none', () => {
  assert.deepEqual(cuts('extend', [385, 5], [385, 25]), [
    { op: 'extend', to: 'W', end: 'end', handle_hex: 'E1' },
    { op: 'extend', to: 'W', end: 'end', handle_hex: 'E2' },
  ])
  assert.equal(drag('extend', [600, 0], [600, 10]), null)
})
