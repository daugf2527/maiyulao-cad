import assert from 'node:assert/strict'
import { test } from 'node:test'
import { apply, flip } from '../../shared/matrix.ts'
import { MAX_POINTS, MAX_TARGETS, type EachAction, type EditTarget, type Vec } from '../../shared/types.ts'
import { CliError } from '../cli/run.ts'
import { additions, curveOperation, eachOperation, needsMoreThan, withHatchOrder } from './operations.ts'
import { blamed, explain } from './refusal.ts'
import { parseEdit } from './request.ts'

const codeFor = (message: string, code = 'INVALID_ARGS') => explain(new CliError(code, message)).code

test('finds the object the CLI complains about', () => {
  const handles = ['1F38', 'A4CEE', '4DCF0', '43']
  assert.deepEqual([...blamed('InvalidArgs: operations[1]: protected reactor 210D (DIMASSOC) on A4CEE', handles)], ['A4CEE'])
  assert.deepEqual([...blamed('LOSSY_WRITE_REFUSED: draw order reference from 0x2DF to 0xA4CEE would be invalidated', handles)], ['A4CEE'])
  const hatch = 'InvalidArgs: associative HATCH 4DCC2 requires co-transforming all 43 boundary handles [4DCC4, 4DCF0]; missing 4DCC4'
  assert.deepEqual([...blamed(hatch, handles)], ['4DCF0'])
  assert.deepEqual([...blamed('entity_properties(1: first=0x43)', handles)], ['43'])
  assert.equal(blamed('entity_properties(1: first=0x43), objects(14)', handles).size, 0)
  assert.equal(blamed('InvalidArgs: edits of drawings with external references are unsupported', handles).size, 0)
})

test('turns each refusal into a code the page can explain', () => {
  assert.equal(codeFor('InvalidArgs: edits of drawings with external references are unsupported'), 'EDIT_XREF')
  assert.equal(codeFor('draw order reference from 0x6C3A to 0x357F would be invalidated', 'LOSSY_WRITE_REFUSED'), 'EDIT_NEEDS_ERASE')
  assert.equal(codeFor('objects(14), xdata(2)', 'LOSSY_WRITE_REFUSED'), 'EDIT_FILE')
  assert.equal(codeFor('operations[0]: locked layer Walls'), 'EDIT_LOCKED')
  assert.equal(codeFor('operations[0]: locked or missing layer Walls'), 'EDIT_LOCKED')
  assert.equal(codeFor('operations[0]: placement requires LINE, ARC, CIRCLE, LWPOLYLINE or static INSERT'), 'EDIT_KIND')
  assert.equal(codeFor('operations[0]: cannot duplicate source XDATA'), 'EDIT_PROTECTED')
  assert.equal(codeFor('operations[0]: array spacing below coordinate precision'), 'EDIT_TOO_FINE')
  assert.equal(codeFor('operations[0]: cutting edge 3E misses target'), 'EDIT_NO_CUT')
  assert.equal(codeFor('operations[0]: offset collapsed or produced multiple paths'), 'EDIT_OFFSET')
  assert.equal(codeFor('operations[0]: join needs an ordered chain with unique matching endpoints'), 'EDIT_JOIN')
  assert.equal(codeFor('operations[0]: corner exceeds available line or coordinate precision'), 'EDIT_CORNER_BIG')
  assert.equal(codeFor('operations[0]: set requires a change'), 'EDIT_SAME')
  assert.equal(codeFor('operations[0]: value requires TEXT'), 'EDIT_OLD')
  assert.equal(codeFor('operations[0]: value requires TEXT or MTEXT'), 'EDIT_KIND')
  assert.equal(codeFor('something new'), 'INVALID_ARGS')
})

const toOperations = (...args: Parameters<typeof eachOperation>) => eachOperation(...args).map((step) => step.operation)

test('writes one operation for each object, with the block name only for blocks', () => {
  const targets = [{ handle_hex: 'A', etype: 'LINE' }, { handle_hex: 'B', etype: 'INSERT', block: '*U4' }]
  assert.deepEqual(toOperations({ op: 'copy', delta: [1, 2] }, targets), [
    { op: 'copy', delta: [1, 2], handle_hex: 'A', etype: 'LINE', id: 'copy0' },
    { op: 'copy', delta: [1, 2], handle_hex: 'B', etype: 'INSERT', block: '*U4', id: 'copy1' },
  ])
  assert.deepEqual(toOperations({ op: 'delete' }, targets.slice(0, 1)), [{ op: 'delete', handle_hex: 'A', etype: 'LINE' }])
})

test('a turned copy is a copy that is then turned around its own new place', () => {
  const line = { handle_hex: 'A', etype: 'LINE' }
  const [copy, rotate] = toOperations({ op: 'rotate', center: [0, 0], angle_deg: 90, copy_at: [10, 0] }, [line]) as Record<string, unknown>[]
  assert.deepEqual([copy!.op, copy!.handle_hex, copy!.id], ['copy', 'A', 'copy0'])
  assert.deepEqual([rotate!.op, rotate!.ref, rotate!.angle_deg, 'handle_hex' in rotate!], ['rotate', 'copy0', 90, false])
  const [dx, dy] = copy!.delta as [number, number]
  assert.ok(Math.abs(dx + 10) < 1e-9 && Math.abs(dy - 10) < 1e-9)
  assert.deepEqual(toOperations({ op: 'scale', center: [0, 0], factor: 3, copy_at: [10, 0] }, [line])[0]!.delta, [20, 0])
})

test('the CLI cannot array text, so text is copied to each place', () => {
  const grid = { op: 'array', rows: 2, cols: 2, spacing: [10, 5] } as const
  assert.equal(toOperations({ ...grid, spacing: [10, 5] }, [{ handle_hex: 'A', etype: 'LINE' }]).length, 1)
  const copies = toOperations({ ...grid, spacing: [10, 5] }, [{ handle_hex: 'B', etype: 'TEXT' }])
  // Each one starts from the one before it, because the CLI takes a source only once.
  assert.deepEqual(copies.map((copy) => copy.delta), [[10, 0], [-10, 5], [10, 0]])
  assert.deepEqual(copies.map((copy) => copy.handle_hex ?? copy.ref), ['B', 'copy0.0', 'copy0.1'])
})

test('a circle of copies is made with two mirrors for each', () => {
  const turned = toOperations({ op: 'polar', center: [1, 1], items: 3, step_deg: 90 }, [{ handle_hex: 'A', etype: 'LINE' }])
  assert.deepEqual(turned.map((mirror) => mirror.handles), [['A'], ['copy0.0'], ['A'], ['copy0.1']])
  const [first, second] = turned.map((mirror) => flip(mirror.axis as [Vec, Vec]))
  const [x, y] = apply(second!, apply(first!, [11, 1]))
  assert.ok(Math.abs(x - 1) < 1e-9 && Math.abs(y - 11) < 1e-9)
})

test('a change with too many operations is refused without making all of them', () => {
  const texts = (count: number): EditTarget[] => Array.from({ length: count }, (_, i) => ({ handle_hex: (i + 1).toString(16), etype: 'TEXT' }))
  const grid = (rows: number, cols: number): EachAction => ({ op: 'array', rows, cols, spacing: [1, 1] })
  const ring = (items: number): EachAction => ({ op: 'polar', center: [0, 0], items, step_deg: 1 })
  // The limit itself is still allowed.
  for (const [action, targets] of [[grid(1, 1025), 1], [grid(1, 1026), 1], [grid(3, 3), 128], [grid(3, 3), 129], [ring(513), 1], [ring(514), 1], [ring(2), 512], [ring(2), 513]] as const) {
    assert.equal(needsMoreThan(MAX_TARGETS, action, texts(targets)), eachOperation(action, texts(targets)).length > MAX_TARGETS)
  }
  assert.equal(needsMoreThan(MAX_TARGETS, grid(100, 100), texts(MAX_TARGETS).map((text) => ({ ...text, etype: 'LINE' }))), false)
  // Everything after the first object is never looked at.
  let seen = 0
  const watched = texts(MAX_TARGETS).map((text) => ({ ...text, get etype() { seen++; return 'TEXT' } }))
  for (const action of [grid(100, 100), ring(10_000)]) assert.equal(needsMoreThan(MAX_TARGETS, action, watched), true)
  assert.ok(seen <= 3, String(seen))
})

test('a change to lines is one operation, about one object or about all of them', () => {
  const [a, b] = [{ handle_hex: 'A', etype: 'LINE' }, { handle_hex: 'B', etype: 'LINE' }]
  assert.deepEqual(curveOperation({ op: 'break', at: [1, 2] }, [a]), { op: 'break', at: [1, 2], handle_hex: 'A' })
  assert.deepEqual(curveOperation({ op: 'join', tolerance: 0 }, [a, b]), { op: 'join', tolerance: 0, handles: ['A', 'B'] })
})

test('only well-formed changes get through, without anything extra', () => {
  const targets = [{ handle_hex: 'A', etype: 'LINE' }]
  const parse = (action: object) => parseEdit({ action, targets }).action
  assert.deepEqual(parse({ op: 'rotate', center: [0, 0], angle_deg: 30, layer: 'x' }), { op: 'rotate', center: [0, 0], angle_deg: 30 })
  assert.deepEqual(parse({ op: 'extend', to: '1F', end: 'start' }), { op: 'extend', to: '1F', end: 'start' })
  for (const bad of [
    { op: 'scale', center: [0, 0], factor: 0 },
    { op: 'array', rows: 1.5, cols: 2, spacing: [1, 1] },
    { op: 'array', rows: 9999, cols: 9999, spacing: [1, 1] },
    { op: 'extend', to: '../x', end: 'end' },
    { op: 'cuts', cuts: [{ op: 'trim', handle_hex: 'A', pick: [0, 0] }] },
    { op: 'cuts', cuts: [{ op: 'break', handle_hex: 'A', at: [0, 0] }] },
    { op: 'offset', distance: 5, side: 'up' },
    { op: 'fillet', radius: -1, picks: [[0, 0], [1, 1]] },
    { op: 'explode' },
  ]) assert.throws(() => parse(bad), CliError)
})

test('new values are sent without the type of the object, which the CLI does not take here', () => {
  assert.deepEqual(toOperations({ op: 'set', color: 1, lineweight: 50 }, [{ handle_hex: 'A', etype: 'LINE' }]), [
    { op: 'set', color: 1, lineweight: 50, handle_hex: 'A' },
  ])
})

test('only values that the CLI knows get through', () => {
  const set = (settings: object) => parseEdit({ action: { op: 'set', ...settings }, targets: [{ handle_hex: '1F', etype: 'LINE' }] }).action
  assert.deepEqual(set({ layer: 'Walls', color: 255, extra: 1 }), { op: 'set', layer: 'Walls', color: 255 })
  assert.deepEqual(set({ lineweight: 0 }), { op: 'set', lineweight: 0 })
  assert.deepEqual(set({ value: 'two\nlines' }), { op: 'set', value: 'two\nlines' })
  for (const bad of [{}, { color: 256 }, { color: 1.5 }, { lineweight: 26 }, { lineweight: null }, { layer: '' }, { value: ' ' }, { color: 1, linetype: 3 }]) {
    assert.throws(() => set(bad), CliError, JSON.stringify(bad))
  }
})

const add = (shape: object, look: object = {}) => {
  const { action } = parseEdit({ action: { op: 'add', layer: '0', ...look, shapes: [shape] }, targets: [] })
  return action.op === 'add' ? action : assert.fail()
}

test('every kind of new object gets through with only its own fields', () => {
  const size = { type: 'dimension', from: [0, 0], to: [10, 0], text_middle_point: [5, 6], style: 'Standard' }
  const fill = { type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], bulges: [0, 0, 0], holes: [[[1, 1], [2, 1]]], hole_bulges: [[1, 1]] }
  for (const shape of [
    { type: 'ellipse', center: [0, 0], major_axis: [5, 0], ratio: 0.5 },
    { ...size, mode: 'linear', axis: 'x', dim_line_point: [10, 5] },
    { ...size, mode: 'aligned', dim_line_point: [10, 5] },
    { ...size, mode: 'diameter', offset: 0 },
    { ...size, mode: 'angular', vertex: [0, 5], offset: 4 },
    { ...fill, pattern: 'SOLID' },
    { ...fill, pattern: 'ANSI31', pattern_scale: 2, pattern_angle: 45 },
    { type: 'leader', points: [[0, 0], [5, 5]], style: 'Standard' },
    { type: 'mtext', at: [0, 0], value: '一\n{b} \\P', height: 1, width: 0 },
    { type: 'text', at: [0, 0], value: 'x', height: 1, rotation_deg: 0, justify: 'MC' },
  ]) assert.deepEqual(add({ ...shape, extra: 1 }).shapes, [shape])
  assert.deepEqual(add({ ...fill, pattern: 'SOLID', pattern_scale: 3 }).shapes, [{ ...fill, pattern: 'SOLID' }])
  for (const bad of [
    { type: 'ellipse', center: [0, 0], major_axis: [5, 0], ratio: 1.5 },
    { ...size, mode: 'linear', dim_line_point: [10, 5] },
    { ...size, mode: 'radius', offset: -1 },
    { ...fill, pattern: 'NOPE', pattern_scale: 1, pattern_angle: 0 },
    { ...fill, pattern: 'ANSI31' },
    { ...fill, pattern: 'SOLID', hole_bulges: [] },
    { type: 'leader', points: [[0, 0]], style: 'Standard' },
    { type: 'mtext', at: [0, 0], value: ' \n', height: 1, width: 5 },
    { type: 'mtext', at: [0, 0], value: 'half \ud83d', height: 1, width: 5 },
    { ...size, mode: 'diameter', offset: 0, style: 'Plan \ud83d' },
    { type: 'leader', points: [[0, 0], [5, 5]], style: '\ude00' },
    { type: 'mtext', at: [0, 0], value: 'a\tb', height: 1, width: 5 },
    { type: 'mtext', at: [0, 0], value: 'x', height: 1, width: -1 },
    { type: 'mtext', at: [0, 0], value: 'x'.repeat(16_385), height: 1, width: 5 },
    { type: 'text', at: [0, 0], value: 'x', height: 1, rotation_deg: 0, justify: 'UP' },
  ]) assert.throws(() => add(bad), CliError, JSON.stringify(bad))
})

test('new objects carry their own colour, line type and line weight', () => {
  const line = { type: 'line', from: [0, 0], to: [1, 1] }
  assert.deepEqual(additions(add(line, { color: 1, lineweight: 50, extra: 2 })), [{ op: 'add', layer: '0', color: 1, lineweight: 50, ...line }])
  assert.throws(() => add(line, { color: 256 }), CliError)
})

test('one object can be cut in more than one place', () => {
  const across = [[8, -1], [8, 1]]
  const cuts = [{ handle_hex: 'A', op: 'trim', across, pick: [9, 0], extra: 1 }, { handle_hex: 'A', op: 'break', at: [2, 0], to: [4, 0] }, { handle_hex: 'D', op: 'delete' }]
  const targets = [{ handle_hex: 'A', etype: 'LINE' }, { handle_hex: 'D', etype: 'LINE' }]
  const { action } = parseEdit({ action: { op: 'cuts', cuts }, targets })
  const steps = eachOperation(action as EachAction, targets as EditTarget[])
  // Everything that one cut needs is about the same object, so it is left out together when the CLI refuses it.
  assert.deepEqual(steps.map(({ owner }) => owner), ['A', 'A', 'A', 'A', 'D'])
  assert.deepEqual(steps.map(({ operation }) => operation), [
    { op: 'add', type: 'line', id: 'copy0.0', from: [8, -1], to: [8, 1] },
    { op: 'trim', handle_hex: 'A', against: ['copy0.0'], pick: [9, 0] },
    { op: 'delete', ref: 'copy0.0', etype: 'LINE' },
    { op: 'break', handle_hex: 'A', at: [2, 0], to: [4, 0] },
    // The CLI wants to know what kind of object it takes away.
    { op: 'delete', handle_hex: 'D', etype: 'LINE' },
  ])
  for (const bad of [[], [{ handle_hex: 'A', op: 'move' }], [{ op: 'delete' }]]) assert.throws(() => parseEdit({ action: { op: 'cuts', cuts: bad }, targets }), CliError)
})

test('the texts of a block change on their own', () => {
  const set = (settings: object) => parseEdit({ action: { op: 'set', ...settings }, targets: [{ handle_hex: '1F', etype: 'INSERT' }] }).action
  assert.deepEqual(set({ attributes: { DATE: '2026', NOTE: '' } }), { op: 'set', attributes: { DATE: '2026', NOTE: '' } })
  for (const bad of [{ attributes: {} }, { attributes: { A: 1 } }, { attributes: { A: 'two\nlines' } }, { attributes: { A: 'x' }, color: 1 }]) assert.throws(() => set(bad), CliError)
})

test('names of layers, types and blocks are checked, and one wrong object stops the whole change', () => {
  const good = { handle_hex: 'A', etype: 'LINE' }
  const line = { type: 'line', from: [0, 0], to: [1, 1] }
  const add = (layer: unknown) => parseEdit({ action: { op: 'add', layer, shapes: [line] } })
  const erase = (target: object) => parseEdit({ action: { op: 'delete' }, targets: [good, target] })
  assert.deepEqual(erase({ handle_hex: 'B', etype: 'INSERT', block: '*U4', extra: 1 }).targets[1], { handle_hex: 'B', etype: 'INSERT', block: '*U4' })
  add('墙体 (new)')
  for (const bad of ['', ' ', 'a\0b', 'a\nb', 'x'.repeat(256), 5, null]) {
    assert.throws(() => add(bad), { code: 'BAD_EDIT' }, JSON.stringify(bad))
    assert.throws(() => erase({ ...good, etype: bad }), { code: 'BAD_EDIT' }, JSON.stringify(bad))
    assert.throws(() => erase({ ...good, block: bad }), { code: 'BAD_EDIT' }, JSON.stringify(bad))
  }
  assert.throws(() => erase({ handle_hex: '../x', etype: 'LINE' }), { code: 'BAD_EDIT' })
})

test('long lists stop at a limit', () => {
  const many = <T>(count: number, item: T): T[] => Array.from({ length: count }, () => item)
  const ring = (count: number) => ({ points: many(count, [0, 0]), bulges: many(count, 0) })
  const holes = (count: number, corners: number) => ({ holes: many(count, ring(corners).points), hole_bulges: many(count, ring(corners).bulges) })
  const fill = { type: 'hatch', pattern: 'SOLID', ...ring(4), ...holes(0, 0) }
  const [polyline, leader] = [{ type: 'polyline', closed: false }, { type: 'leader', style: 'Standard' }]
  for (const good of [
    { ...polyline, ...ring(MAX_POINTS) }, { ...leader, points: ring(4096).points }, { ...fill, ...ring(4096) }, { ...fill, ...holes(256, 2) }, { ...fill, ...holes(1, 4092) },
  ]) assert.equal(add(good).shapes.length, 1)
  for (const bad of [
    { ...polyline, ...ring(MAX_POINTS + 1) }, { ...leader, points: ring(4097).points }, { ...fill, ...ring(4097) }, { ...fill, ...holes(257, 2) }, { ...fill, ...holes(1, 4093) },
  ]) assert.throws(() => add(bad), { code: 'BAD_EDIT' })

  const targets = [{ handle_hex: 'A', etype: 'LINE' }]
  const change = (action: object) => parseEdit({ action, targets }).action.op
  const cuts = (count: number) => ({ op: 'cuts', cuts: many(count, { op: 'break', handle_hex: 'A', at: [0, 0], to: [1, 1] }) })
  const texts = (count: number) => ({ op: 'set', attributes: Object.fromEntries(many(count, '').map((text, i) => [`TAG${i}`, text])) })
  for (const good of [cuts(MAX_TARGETS), texts(1000)]) assert.equal(change(good), good.op)
  assert.throws(() => change(texts(1001)), { code: 'BAD_EDIT' })
  assert.throws(() => change(cuts(MAX_TARGETS + 1)), { code: 'EDIT_TOO_MANY' })
})

test('a cut of an object that was not chosen is refused, not left out', () => {
  const cuts = [{ handle_hex: 'A', op: 'delete' }, { handle_hex: 'B', op: 'delete' }]
  assert.throws(() => parseEdit({ action: { op: 'cuts', cuts }, targets: [{ handle_hex: 'A', etype: 'LINE' }] }), { code: 'BAD_EDIT' })
})

test('new objects have the same checks for names and texts as everything else', () => {
  const text = { type: 'text', at: [0, 0], height: 1, rotation_deg: 0 }
  const leader = { type: 'leader', points: [[0, 0], [5, 5]] }
  assert.equal(add({ ...text, value: 'Ø50 墙体' }).shapes.length, 1)
  for (const bad of ['', 'a\tb', 'a\nb', 'x'.repeat(256), 5]) {
    assert.throws(() => add({ ...text, value: bad }), { code: 'BAD_EDIT' }, JSON.stringify(bad))
    assert.throws(() => add({ ...leader, style: bad }), { code: 'BAD_EDIT' }, JSON.stringify(bad))
  }
  assert.throws(() => add({ type: 'line', from: [0, 0], to: [1, 1] }, { linetype: 'a\nb' }), { code: 'BAD_EDIT' })
})

test('one draw order operation keeps the selected objects together and separate from the references', () => {
  const targets = [{ handle_hex: 'A1', etype: 'TEXT' }, { handle_hex: 'B2', etype: 'INSERT' }]
  const parse = (fields: object) => parseEdit({ targets, action: { op: 'draw_order', ...fields } }).action
  for (const fields of [{ to: 'front' }, { to: 'back' }, { below: ['C3', 'D4'] }]) {
    const action = parse({ ...fields, handles: ['DEAD'] })
    assert.deepEqual(action, { op: 'draw_order', ...fields })
    assert.ok(action.op === 'draw_order')
    assert.deepEqual(curveOperation(action, targets), { ...action, handles: ['A1', 'B2'] })
  }
  for (const fields of [{}, { to: 'above' }, { below: [] }, { below: ['C3'], to: 'back' }, { below: ['a1'] },
    { below: ['0B2'] }, { below: ['C', 'c'] }, { below: ['foo'] }, { below: Array(MAX_TARGETS + 1).fill('C') }]) {
    assert.throws(() => parse(fields), CliError)
  }
  assert.throws(() => parseEdit({ targets: [targets[0], targets[0]], action: { op: 'draw_order', to: 'front' } }), CliError)
})

test('new hatches go to the back together in the edit that adds them', () => {
  const fill = { type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], bulges: [0, 0, 0], holes: [], hole_bulges: [], pattern: 'SOLID' }
  const action = add(fill)
  const ops = additions({ ...action, shapes: [...action.shapes, ...action.shapes] })
  assert.equal(ops.length, 3)
  const refs = ops.slice(0, 2).map((step) => step.id)
  assert.ok(refs.every((id) => typeof id === 'string'))
  assert.equal(new Set(refs).size, 2)
  assert.deepEqual(ops[2], { op: 'draw_order', refs, to: 'back' })
  const mixed = withHatchOrder([{ op: 'add', layer: 'Wall', type: 'line', from: [0, 0], to: [1, 0] }, { op: 'add', layer: 'Wall', ...fill }], true)
  assert.deepEqual(mixed.map(({ op, id }) => [op, id]), [['add', undefined], ['add', 'fill1'], ['draw_order', undefined]])
  assert.deepEqual(mixed[2], { op: 'draw_order', refs: ['fill1'], to: 'back' })
  assert.equal(withHatchOrder([{ op: 'add', layer: 'Wall', ...fill }], false).length, 1)
})
