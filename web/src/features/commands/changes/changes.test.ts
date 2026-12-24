import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Edge, Entity, SnapGeometry, Vec } from '../../../../shared/types.ts'
import { curveFinder } from '../../../lib/curves.ts'
import { isArc, pointAt } from '../../../lib/edges.ts'
import { bulgeArc } from '../../../lib/shapes.ts'
import type { ChangeTool } from '../../../lib/types.ts'
import { optionFor } from '../options.ts'
import { FIRST_SETTINGS, fits, run, type Answer, type Context } from './script.ts'
import { SCRIPTS } from './scripts.ts'

/** The same shapes as were tried with the CLI itself, so the answers here are known to work there. */
const OBJECTS: Record<string, [etype: string, closed: boolean, edges: Edge[], layer?: number]> = {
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
}
const names = Object.keys(OBJECTS)
const geometry: SnapGeometry = {
  layers: ['Walls', 'Doors'],
  objects: names.map((handle_hex) => ({ handle_hex, etype: OBJECTS[handle_hex]![0], closed: OBJECTS[handle_hex]![1] })),
  edges: names.flatMap((name, owner) => OBJECTS[name]![2].map((edge) => ({ ...edge, owner, layer: OBJECTS[name]![3] ?? 0 }))),
  ends: [],
}
const finder = curveFinder(geometry, { hidden: new Set(), gone: new Set() })
const entity = (name: string): Entity => {
  const [etype, closed, edges] = OBJECTS[name]!
  const points = [pointAt(edges[0]!, 0), pointAt(edges.at(-1)!, 1)].map(({ x, y }): Vec => [x, y])
  const bbox: Entity['bbox'] = [Math.min(points[0]![0], points[1]![0]), Math.min(points[0]![1], points[1]![1]), Math.max(points[0]![0], points[1]![0]), Math.max(points[0]![1], points[1]![1])]
  return { handle_hex: name, etype, layer: 'Walls', bbox, text: null, length: 0, area: 0, parts: [{ etype, layer: 'Walls', bbox, points, closed }] }
}

/** Answers a command: a point, a number, the letters of an option, or a click on an object. */
type Input = [number, number] | number | string | { on: [number, number]; shift?: boolean }
function command(tool: ChangeTool, inputs: Input[], selected: string[] = [], settings = FIRST_SETTINGS) {
  const context: Context = { selection: selected.map(entity), finder }
  const answers: Answer[] = []
  for (const input of inputs) {
    const { question } = run(SCRIPTS[tool], answers, context, settings)
    assert.ok(question, `${tool} asks nothing more before ${JSON.stringify(input)}`)
    let answer: Answer
    if (typeof input === 'number') answer = { kind: 'number', value: input }
    else if (input === '') answer = question.offer!
    else if (typeof input === 'string') answer = { kind: 'option', id: optionFor(question.options ?? [], input)! }
    else if (Array.isArray(input)) answer = { kind: 'point', at: { x: input[0], y: input[1] } }
    else {
      const at = { x: input.on[0], y: input.on[1] }
      const curve = finder.curveAt(at, 2)
      assert.ok(curve && curve !== 'changing', `nothing at ${input.on.join()}`)
      answer = { kind: 'pick', pick: { curve, at, shift: input.shift ?? false } }
    }
    assert.ok(fits(question, answer), `${tool}: ${JSON.stringify(input)} does not fit ${question.prompt}`)
    answers.push(answer)
  }
  return { ...run(SCRIPTS[tool], answers, context, settings), answers }
}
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
  assert.deepEqual(middle.action, { op: 'trim', against: ['V1', 'V2'], pick: [45, 0] })
  near(ends(middle.sketch!.gone[0]!), [30, 0, 60, 0])
  const last = change('trim', [{ on: [80, 0] }])
  assert.deepEqual(last.action, { op: 'trim', against: ['V2'], pick: [80, 0] })
  near(ends(last.sketch!.gone[0]!), [60, 0, 100, 0])
  const [top] = change('trim', [{ on: [150, 20] }]).sketch!.gone
  near(ends(top!), [150 + Math.sqrt(375), 5, 150 - Math.sqrt(375), 5])
  // Across the start of the circle.
  assert.equal(change('trim', [{ on: [150, -20] }]).sketch!.gone.length, 2)
  // Nothing crosses it, so all of it goes.
  assert.deepEqual(change('trim', [{ on: [50, -50] }]).action, { op: 'delete' })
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
