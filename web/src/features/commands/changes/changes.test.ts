import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Edge, Vec } from '../../../../shared/types.ts'
import { gapTo, isArc, pointAt, toPoint } from '../../../lib/edges.ts'
import { distance } from '../../../lib/points.ts'
import { bulgeArc, ringOf } from '../../../lib/shapes.ts'
import { fits } from './script.ts'
import { commandOn } from './testing.ts'

/** The same shapes as were tried with the CLI itself, so the answers here are known to work there. */
const { command } = commandOn({
  H: ['LINE', false, [{ a: [0, 0], b: [100, 0] }]],
  V1: ['LINE', false, [{ a: [30, -20], b: [30, 20] }]],
  V2: ['LINE', false, [{ a: [60, -20], b: [60, 0] }]],
  C: ['CIRCLE', true, [{ center: [150, 0], radius: 20, start: 0, sweep: 2 * Math.PI }]],
  CL: ['LINE', false, [{ a: [120, 5], b: [180, 5] }]],
  A: ['ARC', false, [{ center: [0, 100], radius: 40, start: 0, sweep: Math.PI / 2 }]],
  AV: ['LINE', false, [{ a: [-30, 60], b: [-30, 140] }]],
  P: ['LWPOLYLINE', false, [{ a: [200, 0], b: [250, 0] }, bulgeArc([250, 0], [250, 50], Math.SQRT2 - 1)]],
  R: ['LWPOLYLINE', true, [
    { a: [200, 100], b: [300, 100] }, { a: [300, 100], b: [300, 150] }, { a: [300, 150], b: [200, 150] }, { a: [200, 150], b: [200, 100] },
  ]],
  J1: ['LINE', false, [{ a: [0, 200], b: [50, 200] }]],
  J2: ['LINE', false, [{ a: [80, 250], b: [50, 200] }]],
  PL: ['LINE', false, [{ a: [0, -50], b: [100, -50] }]],
  D: ['LINE', false, [{ a: [400, 0], b: [400, 50] }], 1],
})
function change(...args: Parameters<typeof command>) {
  const { ending } = command(...args)
  assert.ok(ending && 'edit' in ending, JSON.stringify(ending))
  return ending.edit
}
const refusal = (...args: Parameters<typeof command>) => {
  const { ending } = command(...args)
  return ending && 'problem' in ending ? ending.problem : null
}
const near = (actual: number[], wanted: number[]) =>
  assert.ok(actual.length === wanted.length && actual.every((value, i) => Math.abs(value - wanted[i]!) < 1e-6), `${actual} is not ${wanted}`)
const ends = (edge: Edge) => [pointAt(edge, 0), pointAt(edge, 1)].flatMap(({ x, y }) => [x, y])

test('ROTATE by angle, by point, with a copy and from a reference', () => {
  assert.deepEqual(change('rotate', [[0, 0], 30], ['H']).action, { op: 'rotate', center: [0, 0], angle_deg: 30 })
  assert.deepEqual(change('rotate', [[0, 0], [0, 7]], ['H']).action, { op: 'rotate', center: [0, 0], angle_deg: 90 })
  assert.deepEqual(change('rotate', [[0, 0], 'C', 30], ['H']).action, { op: 'rotate', center: [0, 0], angle_deg: 30, copy_at: [100, 0] })
  assert.deepEqual(change('rotate', [[0, 0], 'R', [0, 0], [0, 5], 100], ['H']).action, { op: 'rotate', center: [0, 0], angle_deg: 10 })
  // Turning by nothing changes nothing.
  assert.equal(command('rotate', [[0, 0], 0], ['H']).ending, null)
  // Enter turns by the last angle again.
  const { settings } = command('rotate', [[0, 0], 30], ['H'])
  assert.deepEqual(command('rotate', [[0, 0]], ['H'], settings).question?.offer, { kind: 'number', value: 30 })
  assert.equal(command('rotate', [[0, 0]], ['H']).question?.offer, undefined)
})

test('SCALE by factor and from a reference length', () => {
  assert.deepEqual(change('scale', [[1, 2], 2], ['C']).action, { op: 'scale', center: [1, 2], factor: 2 })
  assert.deepEqual(change('scale', [[0, 0], 'R', 50, 100], ['C']).action, { op: 'scale', center: [0, 0], factor: 2 })
  assert.deepEqual(change('scale', [[0, 0], 'R', [0, 0], [0, 4], [0, 12]], ['C']).action, { op: 'scale', center: [0, 0], factor: 3 })
  const { question } = command('scale', [[0, 0]], ['C'])
  assert.equal(fits(question!, { kind: 'number', value: -1 }), false)
})

test('COPY goes on from the same base point', () => {
  const { ending, kept } = command('copy', [[0, 0], [5, 5]], ['H'])
  assert.deepEqual([ending?.again, kept], [true, 1])
})

test('MIRROR keeps the originals unless told otherwise, and shows the result while it asks', () => {
  const axis = [[0, 0], [0, 10]]
  assert.deepEqual(command('mirror', [[0, 0], [0, 10]], ['H']).question?.shows?.action, { op: 'mirror', axis, keep_source: true })
  assert.deepEqual(change('mirror', [[0, 0], [0, 10], ''], ['H']).action, { op: 'mirror', axis, keep_source: true })
  assert.deepEqual(change('mirror', [[0, 0], [0, 10], 'Y'], ['H']).action, { op: 'mirror', axis, keep_source: false })
})

test('ARRAY in rows and columns, and around a point', () => {
  assert.deepEqual(change('array', ['', 2, 3, 40, 50], ['H']).action, { op: 'array', rows: 2, cols: 3, spacing: [50, 40] })
  assert.deepEqual(change('array', ['R', 2, 3, [0, 0], [50, -40]], ['H']).action, { op: 'array', rows: 2, cols: 3, spacing: [50, -40] })
  assert.deepEqual(change('array', ['R', 2, 3, 33, [0, 0], [50, 4]], ['H']).action, { op: 'array', rows: 2, cols: 3, spacing: [50, 33] }, 'the row spacing that was typed stays')
  // The sizes that are offered leave room between the objects.
  assert.deepEqual(change('array', ['', 1, 3, ''], ['H']).action, { op: 'array', rows: 1, cols: 3, spacing: [150, 0] })
  assert.deepEqual(change('array', ['PO', [0, 0], 4, ''], ['H']).action, { op: 'polar', center: [0, 0], items: 4, step_deg: 90 })
  assert.deepEqual(change('array', ['PO', [0, 0], 4, 90], ['H']).action, { op: 'polar', center: [0, 0], items: 4, step_deg: 30 })
  assert.equal(command('array', ['', 2, 3], ['H']).settings.columns, 3)
  // The pointer over the drawing counts as a first corner, and the copies must stay in view.
  assert.ok(command('array', ['', 2, 3, [0, 0]], ['H']).question?.shows)
})

test('TRIM takes the piece between the two nearest crossings', () => {
  const middle = change('trim', [{ on: [45, 0] }])
  assert.deepEqual(middle.action, { op: 'cuts', cuts: [{ op: 'break', handle_hex: 'H', at: [30, 0], to: [60, 0] }] })
  near(ends(middle.sketch!.gone[0]!), [30, 0, 60, 0])
  const last = change('trim', [{ on: [80, 0] }])
  const [end] = last.action.op === 'cuts' ? last.action.cuts : []
  assert.ok(end?.op === 'trim')
  assert.deepEqual([end.handle_hex, end.pick, end.across.map(([x]) => x)], ['H', [80, 0], [60, 60]])
  near(ends(last.sketch!.gone[0]!), [60, 0, 100, 0])
  const [top] = change('trim', [{ on: [150, 20] }]).sketch!.gone
  near(ends(top!), [150 + Math.sqrt(375), 5, 150 - Math.sqrt(375), 5])
  // Across the start of the circle.
  assert.equal(change('trim', [{ on: [150, -20] }]).sketch!.gone.length, 2)
  // Nothing crosses it, so all of it goes.
  assert.deepEqual(change('trim', [{ on: [50, -50] }]).action, { op: 'cuts', cuts: [{ op: 'delete', handle_hex: 'PL' }] })
})

test('EXTEND goes to the first thing in the way, and Shift swaps it with TRIM', () => {
  const down = change('extend', [{ on: [60, -18] }])
  assert.deepEqual(down.action, { op: 'extend', to: 'PL', end: 'start' })
  near(ends(down.sketch!.shown[0]!), [60, -20, 60, -50])
  assert.deepEqual(change('trim', [{ on: [60, -18], shift: true }]).action, down.action)
  const arc = change('extend', [{ on: [1, 140] }])
  assert.deepEqual(arc.action, { op: 'extend', to: 'AV', end: 'end' })
  near(ends(arc.sketch!.shown[0]!), [0, 140, -30, 100 + Math.sqrt(700)])
  assert.equal(refusal('extend', [{ on: [150, 20] }]), 'EDIT_NO_EDGE')
})

test('BREAK between two points, at one point, and around a circle', () => {
  assert.deepEqual(change('break', [{ on: [10, 0] }, [20, 3]]).action, { op: 'break', at: [10, 0], to: [20, 0] })
  assert.deepEqual(change('break', [{ on: [10, 0] }, 'F', [15, 0], [20, 3]]).action, { op: 'break', at: [15, 0], to: [20, 0] })
  assert.deepEqual(change('break', [{ on: [10, 0] }, '@']).action, { op: 'break', at: [10, 0] })
  near(ends(change('break', [{ on: [170, 0] }, [150, 20]]).sketch!.gone[0]!), [170, 0, 150, 20])
  assert.equal(refusal('break', [{ on: [170, 0] }, '@']), 'EDIT_BREAK')
  assert.equal(refusal('break', [{ on: [10, 0] }, [500, 0]]), 'EDIT_BREAK')
})

test('OFFSET picks the side of the pointer and goes on with the same distance', () => {
  const { ending, kept, settings } = command('offset', [5, { on: [50, 0] }, [50, 9]])
  assert.ok(ending && 'edit' in ending)
  assert.deepEqual(ending.edit.action, { op: 'offset', distance: 5, side: 'left' })
  assert.deepEqual([ending.again, kept, settings.offset], [true, 1, 5])
  assert.deepEqual(change('offset', [5, { on: [170, 0] }, [150, 1]]).action, { op: 'offset', distance: 5, side: 'inside' })
  assert.deepEqual(change('offset', ['T', { on: [170, 0] }, [150, 30]]).action, { op: 'offset', distance: 10, side: 'outside' })
  assert.equal(refusal('offset', [25, { on: [170, 0] }, [150, 1]]), 'EDIT_OFFSET')
})

test('OFFSET of a polyline rounds outer corners and cuts inner ones, as the CLI does', () => {
  const outside = change('offset', [5, { on: [250, 100] }, [195, 95]])
  assert.deepEqual(outside.action, { op: 'offset', distance: 5, side: 'right' })
  assert.equal(outside.sketch!.shown.filter(isArc).length, 4)
  const inside = change('offset', [5, { on: [250, 100] }, [250, 110]])
  assert.deepEqual(inside.action, { op: 'offset', distance: 5, side: 'left' })
  assert.equal(inside.sketch!.shown.length, 4)
  near(ends(inside.sketch!.shown[0]!), [205, 105, 295, 105])
  // The rectangle is too low for this, so there is no preview and the CLI decides.
  assert.deepEqual(change('offset', [30, { on: [250, 100] }, [250, 110]]).sketch!.shown, [])
  const bent = change('offset', [5, { on: [220, 0] }, [220, 9]])
  // The CLI ends this one at 246.464, 46.464.
  near(ends(bent.sketch!.shown[1]!).slice(2).map((value) => Math.round(value * 1000) / 1000), [246.464, 46.464])
})

type Shape = [etype: string, closed: boolean, edges: Edge[]]
const openLine = (points: Vec[], bulges: number[] = []): Shape => ['LWPOLYLINE', false, ringOf(points, bulges, false)]
const FLAT: Shape = ['LINE', false, [{ a: [0, 0], b: [100, 0] }]]
const QUARTER: Shape = ['ARC', false, [{ center: [0, 200], radius: 40, start: 0, sweep: Math.PI / 2 }]]
const BENT = openLine([[0, 0], [100, 0], [100, 50]])
const RING: Shape = ['LWPOLYLINE', true, ringOf([[200, 100], [300, 100], [300, 150], [200, 150]], [], true)]
/** The bulge of a quarter turn. All these arcs are on the circle around 0,0 with a radius of 40. */
const TURN = Math.tan(Math.PI / 8)
/** Arcs at the ends of a polyline, that turn left and right. The circle bends away from its own tangent, which must not decide the side. */
const LEFT_START = openLine([[40, 0], [0, 40], [-60, 40]], [TURN])
const LEFT_END = openLine([[-60, -40], [0, -40], [40, 0]], [0, TURN])
const RIGHT_START = openLine([[0, 40], [40, 0], [40, -60]], [-TURN])
const RIGHT_END = openLine([[40, 60], [40, 0], [0, -40]], [0, -TURN])
const NEAR = Math.hypot(30, 45) - 40
const INSIDE = 40 - Math.hypot(20, 20)

/** Runs OFFSET on one object alone, so nothing else is near the click. */
function offsetOf(shape: Shape, at: Vec, by: number | 'T' = 'T') {
  const { x, y } = pointAt(shape[2].at(-1)!, 0.5)
  return commandOn({ X: shape }).command('offset', [by, { on: [x, y] }, at]).ending
}
function offsetEdit(shape: Shape, at: Vec, by?: number) {
  const ending = offsetOf(shape, at, by)
  assert.ok(ending && 'edit' in ending, JSON.stringify(ending))
  const { action, sketch } = ending.edit
  assert.ok(action.op === 'offset')
  return { action, shown: sketch!.shown }
}
/** How far a point is from the endless line or the whole circle of an edge. */
function awayFrom(edge: Edge, at: Vec) {
  if (isArc(edge)) return Math.abs(distance(toPoint(edge.center), toPoint(at)) - edge.radius)
  const [dx, dy] = [edge.b[0] - edge.a[0], edge.b[1] - edge.a[1]]
  return Math.abs(dx * (at[1] - edge.a[1]) - dy * (at[0] - edge.a[0])) / Math.hypot(dx, dy)
}

const BEYOND: [what: string, shape: Shape, end: 'start' | 'end', at: Vec, distance: number, side: string][] = [
  ['a line, left', FLAT, 'start', [-40, 10], 10, 'left'],
  ['a line, right', FLAT, 'start', [-40, -10], 10, 'right'],
  ['a line, left', FLAT, 'end', [150, 10], 10, 'left'],
  ['a line, right', FLAT, 'end', [150, -10], 10, 'right'],
  ['an arc, inside', QUARTER, 'start', [0, 170], 10, 'inside'],
  ['an arc, outside', QUARTER, 'start', [0, 140], 20, 'outside'],
  ['an arc, inside', QUARTER, 'end', [-30, 200], 10, 'inside'],
  ['an arc, outside', QUARTER, 'end', [-60, 200], 20, 'outside'],
  ['a polyline, left', BENT, 'start', [-40, 10], 10, 'left'],
  ['a polyline, right', BENT, 'start', [-40, -10], 10, 'right'],
  ['a polyline, left', BENT, 'end', [90, 80], 10, 'left'],
  ['a polyline, right', BENT, 'end', [110, 80], 10, 'right'],
  ['a left arc, inside', LEFT_START, 'start', [20, -20], INSIDE, 'left'],
  ['a left arc, between circle and tangent', LEFT_START, 'start', [30, -45], NEAR, 'right'],
  ['a left arc, past the tangent', LEFT_START, 'start', [60, -45], 35, 'right'],
  ['a left arc, inside', LEFT_END, 'end', [20, 20], INSIDE, 'left'],
  ['a left arc, between circle and tangent', LEFT_END, 'end', [30, 45], NEAR, 'right'],
  ['a left arc, past the tangent', LEFT_END, 'end', [60, 45], 35, 'right'],
  ['a right arc, inside', RIGHT_START, 'start', [-20, 20], INSIDE, 'right'],
  ['a right arc, between circle and tangent', RIGHT_START, 'start', [-45, 30], NEAR, 'left'],
  ['a right arc, past the tangent', RIGHT_START, 'start', [-45, 60], 35, 'left'],
  ['a right arc, inside', RIGHT_END, 'end', [-20, -20], INSIDE, 'right'],
  ['a right arc, between circle and tangent', RIGHT_END, 'end', [-45, -30], NEAR, 'left'],
  ['a right arc, past the tangent', RIGHT_END, 'end', [-45, -60], 35, 'left'],
]
for (const [what, shape, end, at, wanted, side] of BEYOND) {
  test(`OFFSET Through a point beyond the ${end} of ${what}`, () => {
    const { action, shown } = offsetEdit(shape, at)
    near([action.distance], [wanted])
    assert.equal(action.side, side)
    near([awayFrom(shown.at(end === 'start' ? 0 : -1)!, at)], [0])
  })
}

const SLANTED: [Vec, Vec] = [[0.1, 0.2], [70.3, 33.7]]
/** A place on the endless line through both points, as inexact as a computer works it out. */
const along = ([a, b]: [Vec, Vec], share: number): Vec => [a[0] + (b[0] - a[0]) * share, a[1] + (b[1] - a[1]) * share]
const ONWARD: [what: string, shape: Shape, at: Vec][] = [
  ['a flat line', FLAT, [150, 0]],
  ['a flat line, before its start', FLAT, [-40, 0]],
  ['a slanted line', ['LINE', false, [{ a: SLANTED[0], b: SLANTED[1] }]], [0.1 + 70.2 * 1.37, 0.2 + 33.5 * 1.37]],
  ['an arc', QUARTER, [40 * Math.cos(3.3), 200 + 40 * Math.sin(3.3)]],
  ['the start of a polyline', openLine([...SLANTED, [70.3, 90]]), along(SLANTED, -0.37)],
  ['the end of a polyline', openLine([[0.1, 90], ...SLANTED]), along(SLANTED, 1.37)],
  ['an arc at the end of a polyline', LEFT_END, [40 * Math.cos(0.7), 40 * Math.sin(0.7)]],
]
for (const [what, shape, at] of ONWARD) {
  test(`OFFSET Through refuses a point on the extension of ${what}`, () => {
    const ending = offsetOf(shape, at)
    assert.equal(ending && 'problem' in ending ? ending.problem : JSON.stringify(ending), 'EDIT_OFFSET')
  })
}

/** Polylines that are not closed, but whose start lies on another part of them. The point is on the extension of their first edge. */
const TOUCHING: [what: string, shape: Shape, at: Vec, distance: number, side: string][] = [
  ['its own end', openLine([[0, 0], [10, 0], [10, 10], [0, 10], [0, 0]]), [-5, 0], 5, 'right'],
  ['its own end, the other way round', openLine([[0, 0], [0, 10], [10, 10], [10, 0], [0, 0]]), [0, -5], 5, 'left'],
  ['the middle of an edge', openLine([[50, 0], [50, 50], [0, 50], [0, 0], [100, 0]]), [50, -10], 10, 'right'],
]
for (const [what, shape, at, wanted, side] of TOUCHING) {
  test(`OFFSET Through uses the part that the start of a polyline touches: ${what}`, () => {
    const { action, shown } = offsetEdit(shape, at)
    near([action.distance], [wanted])
    assert.equal(action.side, side)
    near([Math.min(...shown.map((edge) => gapTo(edge, toPoint(at))))], [0])
  })
}

test('OFFSET Through works beyond the end of a very small line', () => {
  const { action } = offsetEdit(['LINE', false, [{ a: [0, 0], b: [1e-6, 0] }]], [1.5e-6, 1e-7])
  assert.ok(Math.abs(action.distance / 1e-7 - 1) < 1e-6, `${action.distance}`)
  assert.equal(action.side, 'left')
})

const BESIDE: [what: string, shape: Shape, at: Vec, distance: number, side: string][] = [
  ['a line', FLAT, [50, 9], 9, 'left'],
  ['a line, right', FLAT, [50, -9], 9, 'right'],
  ['an arc, outside', QUARTER, [30, 240], 10, 'outside'],
  ['an arc, inside', QUARTER, [18, 224], 10, 'inside'],
  ['a circle', ['CIRCLE', true, [{ center: [150, 0], radius: 20, start: 0, sweep: 2 * Math.PI }]], [150, 30], 10, 'outside'],
  ['a polyline', BENT, [50, 10], 10, 'left'],
  ['the outer corner of a polyline', BENT, [103, -4], 5, 'right'],
  ['an arc at the end of a polyline', LEFT_END, [30, -40], 10, 'right'],
  ['a closed polyline', RING, [250, 110], 10, 'left'],
  ['the outer corner where a closed polyline starts', RING, [197, 96], 5, 'right'],
]
test('OFFSET Through a point beside an object uses the distance to the object itself', () => {
  for (const [what, shape, at, wanted, side] of BESIDE) {
    const { action, shown } = offsetEdit(shape, at)
    near([action.distance], [wanted])
    assert.equal(action.side, side, what)
    near([Math.min(...shown.map((edge) => gapTo(edge, toPoint(at))))], [0])
  }
})

test('OFFSET by a distance keeps that distance beyond an end', () => {
  assert.deepEqual(offsetEdit(FLAT, [150, 10], 5).action, { op: 'offset', distance: 5, side: 'left' })
  assert.deepEqual(offsetEdit(FLAT, [-40, -10], 5).action, { op: 'offset', distance: 5, side: 'right' })
  assert.deepEqual(offsetEdit(FLAT, [150, 0], 5).action, { op: 'offset', distance: 5, side: 'right' })
  assert.deepEqual(offsetEdit(QUARTER, [-60, 200], 5).action, { op: 'offset', distance: 5, side: 'outside' })
  assert.deepEqual(offsetEdit(BENT, [-40, 10], 5).action, { op: 'offset', distance: 5, side: 'left' })
})

test('OFFSET Through keeps a real distance when a polyline begins or ends with the same point twice', () => {
  near([offsetEdit(openLine([[0, 0], [0, 0], [100, 0]]), [-40, 30]).action.distance], [50])
  near([offsetEdit(openLine([[100, 0], [0, 0], [0, 0]]), [-40, 30]).action.distance], [50])
})

test('FILLET with a radius joins two lines with an arc', () => {
  const { ending, settings } = command('fillet', ['R', 5, { on: [10, 200] }, { on: [68, 230] }])
  assert.ok(ending && 'edit' in ending)
  assert.deepEqual(ending.edit.action, { op: 'fillet', radius: 5, picks: [[10, 200], [68, 230]] })
  assert.deepEqual(ending.edit.targets!.map((target) => target.handle_hex), ['J1', 'J2'])
  const [round] = ending.edit.sketch!.shown
  // The CLI's own answer for these two lines.
  near(ends(round!).map((value) => Math.round(value * 1000) / 1000), [47.169, 200, 51.457, 202.428])
  assert.equal(settings.radius, 5)
})

test('FILLET without a radius makes a sharp corner, and says why it cannot', () => {
  const corner = change('fillet', [{ on: [10, 0] }, { on: [60, -10] }])
  assert.deepEqual(corner.action, { op: 'fillet', radius: 0, picks: [[10, 0], [60, -10]] })
  near(ends(corner.sketch!.gone[0]!), [100, 0, 60, 0])
  // Shift makes a sharp corner, and the radius stays for the next one.
  const sharp = command('fillet', ['R', 5, { on: [10, 0] }, { on: [60, -10], shift: true }])
  assert.ok(sharp.ending && 'edit' in sharp.ending)
  assert.deepEqual(sharp.ending.edit.action, corner.action)
  assert.equal(sharp.settings.radius, 5)
  assert.equal(refusal('fillet', [{ on: [10, 0] }, { on: [10, -50] }]), 'EDIT_NO_CORNER')
  assert.equal(refusal('fillet', [{ on: [10, 0] }, { on: [250, 100] }]), 'EDIT_LINES_ONLY')
  assert.equal(refusal('fillet', ['R', 500, { on: [10, 200] }, { on: [68, 230] }]), 'EDIT_CORNER_BIG')
  assert.equal(refusal('fillet', ['R', 5, { on: [10, 0] }, { on: [400, 25] }]), 'EDIT_LAYERS')
  assert.equal(command('fillet', ['M', { on: [10, 0] }, { on: [60, -10] }]).ending?.again, true)
})

test('CHAMFER has a distance on each line', () => {
  const cut = change('chamfer', ['D', 5, 10, { on: [10, 200] }, { on: [68, 230] }])
  assert.deepEqual(cut.action, { op: 'chamfer', distance: 5, distance2: 10, picks: [[10, 200], [68, 230]] })
  near(ends(cut.sketch!.shown[0]!).map((value) => Math.round(value * 1000) / 1000), [45, 200, 55.145, 208.575])
  // Enter offers the first distance again.
  assert.deepEqual(command('chamfer', ['D', 5, '']).settings.distances, [5, 5])
  assert.equal(change('chamfer', [{ on: [10, 0] }, { on: [60, -10] }]).action.op, 'fillet')
})

test('JOIN puts the objects in order, whatever the order they were chosen in', () => {
  const { action, targets } = change('join', [], ['J2', 'J1'])
  assert.deepEqual(action, { op: 'join', tolerance: 0 })
  assert.equal(targets!.length, 2)
  assert.equal(refusal('join', [], ['H', 'J1']), 'EDIT_JOIN')
  assert.equal(refusal('join', [], ['H', 'C']), 'EDIT_JOIN')
})
