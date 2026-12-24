import assert from 'node:assert/strict'
import { test } from 'node:test'
import { apply, flip } from '../../shared/matrix.ts'
import type { Vec } from '../../shared/types.ts'
import { CliError } from '../cli/run.ts'
import { curveOperation, eachOperation } from './operations.ts'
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
  assert.equal(codeFor('draw order reference from 0x6C3A to 0x357F would be invalidated', 'LOSSY_WRITE_REFUSED'), 'EDIT_ORDER')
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

test('a change to lines is one operation, about one object or about all of them', () => {
  const [a, b] = [{ handle_hex: 'A', etype: 'LINE' }, { handle_hex: 'B', etype: 'LINE' }]
  assert.deepEqual(curveOperation({ op: 'trim', against: ['B'], pick: [1, 2] }, [a]), { op: 'trim', against: ['B'], pick: [1, 2], handle_hex: 'A' })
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
    { op: 'trim', against: ['../x'], pick: [0, 0] },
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
