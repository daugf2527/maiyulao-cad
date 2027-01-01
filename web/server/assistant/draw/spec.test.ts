import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Json } from '../../cli/run.ts'
import { convert } from './spec.ts'

const of = (...entities: unknown[]) => convert({ entities })
const size = (more: object) => of({ type: 'dimension', from: [0, 0], to: [40, 30], mode: 'linear', axis: 'x', offset: -5, ...more }).raws[0] as Json

test('each kind that can be drawn becomes a step, with its layer', () => {
  const { raws, refused, leftOut } = of(
    { type: 'line', from: [0, 0], to: [1, 0], layer: 'Wall', id: 'e_1' },
    { type: 'polyline', points: [[0, 0], [1, 0], [1, 1]], closed: true, bulges: [0, 1, 0] },
    { type: 'circle', center: [0, 0], radius: 2 },
    { type: 'arc', center: [0, 0], radius: 2, start_deg: 0, end_deg: 90 },
    { type: 'ellipse', center: [0, 0], major_axis: [3, 0], ratio: 0.5 },
    { type: 'text', at: [0, 0], value: 'a', height: 2, rotation_deg: 30, justify: 'MC' },
    { type: 'mtext', at: [0, 0], value: 'a\nb', height: 2, width: 0, rotation_deg: 0 },
    { type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], holes: [[[1, 1], [2, 1], [2, 2]]] },
    { type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], pattern: 'ansi31', pattern_scale: 4 },
  )
  assert.deepEqual([refused, leftOut], [[], []])
  assert.deepEqual(raws.map(({ type }) => type), ['line', 'polyline', 'circle', 'arc', 'ellipse', 'text', 'mtext', 'hatch', 'hatch'])
  assert.equal(raws[0]!.layer, 'Wall')
  assert.equal(raws[0]!.id, undefined)
  assert.equal(raws[5]!.rotation_deg, 30)
  assert.equal('rotation_deg' in raws[6]!, false)
  assert.deepEqual([raws[7]!.pattern, raws[8]!.pattern], ['SOLID', 'ANSI31'])
})

test('an offset puts the dimension line where the CLI puts it', () => {
  assert.deepEqual(size({}).line_at, [40, -5])
  assert.deepEqual(size({ axis: 'y', offset: 8 }).line_at, [8, 30])
  // 3-4-5: left of the way from the first point to the second, counted from the second.
  const aligned = size({ mode: 'aligned', axis: undefined, offset: 5 })
  assert.deepEqual([aligned.line_at, aligned.axis], [[37, 34], undefined])
  assert.deepEqual(size({ offset: undefined, dim_line_point: [1, 2] }).line_at, [1, 2])
})

test('what cannot be drawn is refused with a reason, and never drawn without saying so', () => {
  const bad = [
    { type: 'insert', block: 'B', at: [0, 0] },
    { type: 'spline', fit_points: [] },
    { type: 'dimension', mode: 'radius', from: [0, 0], to: [1, 0] },
    { type: 'dimension', from: [0, 0], to: [1, 0], mode: 'linear', axis: 'x', offset: 1, text_override: '9' },
    { type: 'dimension', from: [0, 0], to: [1, 1], mode: 'linear', offset: 1 },
    { type: 'dimension', from: [0, 0], to: [1, 0], mode: 'linear', axis: 'x', offset: 0 },
    { type: 'ellipse', center: [0, 0], major_axis: [1, 0], ratio: 0.5, start_angle_deg: 0, end_angle_deg: 90 },
    { type: 'mtext', at: [0, 0], value: 'a', height: 1, rotation_deg: 30 },
    { type: 'hatch', refs: ['e_1'] },
    { type: 'hatch', edges: [] },
    { type: 'hatch', points: [[0, 0]], pattern_scale: 2 },
    { type: 'line', from: [0, 0], to: [1, 0], layout: 'A1' },
  ]
  const { raws, refused } = of(...bad, null)
  assert.deepEqual([raws, refused.length], [[], bad.length + 1])
  assert.ok(refused.every(({ why }) => why.length > 10))
})

test('a look of its own is left out and named, and so is what the draft cannot hold', () => {
  const { raws, leftOut } = convert({
    entities: [{ type: 'line', from: [0, 0], to: [1, 0], color: 1, lineweight: 0.5 }, { type: 'text', at: [0, 0], value: 'a', height: 1, style: 'T' }],
    layouts: [{ name: 'A1' }],
  })
  assert.deepEqual(raws.map((raw) => Object.keys(raw).sort()), [['from', 'to', 'type'], ['at', 'height', 'type', 'value']])
  assert.deepEqual(leftOut, ['color', 'lineweight', 'text style', 'new layouts'])
})

test('an edit of what is drawn stops the whole script', () => {
  assert.throws(() => convert({ entities: [], operations: [{ op: 'fillet' }, { op: 'trim' }, { op: 'trim' }] }), /fillet, trim cannot be used here/)
  assert.throws(() => convert(5), /no drawing/)
})

test('layers that a script makes or changes are named, and those it only draws on are not', () => {
  const entities = [{ type: 'line', from: [0, 0], to: [1, 0], layer: 'Wall' }]
  const left = (...layers: object[]) => convert({ entities, layers }).leftOut
  assert.deepEqual(left({ name: 'Wall', color: 7 }), [])
  for (const layer of [{ name: 'New', color: 7 }, { name: 'Wall', color: 1 }, { name: 'Wall', color: 7, linetype: 'DASHED' }]) assert.equal(left(layer).length, 1)
})
