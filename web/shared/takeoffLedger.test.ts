import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  LEDGER_SCHEMA, REVIEW_SCHEMA, apply, blockLedger, checkLedger, doubleCounted, emptyHistory, redo, replay, rowsOf, uncounted, undo,
  type LedgerMember, type ReviewOp, type TakeoffLedger, type TakeoffReview,
} from './takeoffLedger.ts'

const member = (handle: string, contrib = 1): LedgerMember => ({ handle, contrib, bbox: [0, 0, 1, 1] })

function ledger(overrides: Partial<TakeoffLedger> = {}): TakeoffLedger {
  return {
    schema: LEDGER_SCHEMA,
    doc_fingerprint: 'sha256:a',
    layout: 'Model',
    units: { name: 'Meters', to_meters: 1 },
    scale_source: 'dim_consensus',
    items: [
      { id: 'blk:M1021', kind: 'count', label: 'M1021', source: 'block_count', quantity: 2, members: [member('H1'), member('H2')] },
      { id: 'blk:M1521', kind: 'count', label: 'M1521', source: 'block_count', quantity: 1, members: [member('H3')] },
      { id: 'room:1', kind: 'area', label: '卫生间', source: 'room', quantity: 7.42, members: [member('R1', 7.42)] },
      { id: 'room:2', kind: 'area', label: '卧室', source: 'room', quantity: 12.6, members: [member('R2', 12.6)] },
    ],
    unassigned_candidates: [{ handle: 'C1', reason: 'symbol_like_unmatched' }, { handle: 'R9', reason: 'closed_loop_unassigned' }],
    ...overrides,
  }
}

const review = (ops: ReviewOp[], fingerprint = 'sha256:a'): TakeoffReview => ({ schema: REVIEW_SCHEMA, doc_fingerprint: fingerprint, ops })
const quantities = (base: TakeoffLedger, ops: ReviewOp[], fingerprint?: string) =>
  Object.fromEntries(replay(base, review(ops, fingerprint)).items.map((item) => [item.id, item.quantity]))
const BASE = { 'blk:M1021': 2, 'blk:M1521': 1, 'room:1': 7.42, 'room:2': 12.6 }

test('a sound ledger has no problems and plays back to itself', () => {
  assert.deepEqual(checkLedger(ledger()), [])
  assert.deepEqual(quantities(ledger(), []), BASE)
  assert.ok(replay(ledger(), null).items.every((item) => item.delta === 0 && !item.touched))
})

test('a row whose members do not add up to its quantity is reported, never trusted', () => {
  const base = ledger()
  base.items[0] = { ...base.items[0], quantity: 3 }
  assert.deepEqual(checkLedger(base), [{ code: 'sum_mismatch', item: 'blk:M1021', quantity: 3, sum: 2 }])
})

test('an object in two rows, a bad box and a duplicate row are reported', () => {
  const base = ledger()
  base.items[1] = { ...base.items[1], quantity: 2, members: [member('H3'), member('H1')] }
  base.items[2] = { ...base.items[2], members: [{ handle: 'R1', contrib: 7.42, bbox: [0, 0, Number.NaN, 1] }] }
  base.items.push({ ...base.items[3] })
  const codes = checkLedger(base).map((problem) => problem.code).sort()
  assert.deepEqual(codes, ['bad_bbox', 'double_counted', 'duplicate_item'])
  assert.deepEqual(doubleCounted(replay(base, null)), [{ handle: 'H1', items: ['blk:M1021', 'blk:M1521'] }])
})

test('moving a door to another row keeps the total and touches only those two rows', () => {
  const reviewed = replay(ledger(), review([{ op: 'move', handle: 'H2', from: 'blk:M1021', to: 'blk:M1521', note: '图例为 M1521' }]))
  const byId = Object.fromEntries(reviewed.items.map((item) => [item.id, item]))
  assert.equal(byId['blk:M1021'].quantity, 1)
  assert.equal(byId['blk:M1021'].delta, -1)
  assert.equal(byId['blk:M1521'].quantity, 2)
  assert.equal(byId['blk:M1521'].delta, 1)
  assert.equal(byId['room:1'].touched, false)
  assert.equal(byId['blk:M1021'].quantity + byId['blk:M1521'].quantity, 3)
  assert.deepEqual(rowsOf(reviewed, 'H2'), [{ item: 'blk:M1521', label: 'M1521', contrib: 1 }])
})

test('adding a missed room changes only its row, to the digit', () => {
  const got = quantities(ledger(), [{ op: 'add', handle: 'R9', to: 'room:1', member: { contrib: 3.1, bbox: [0, 0, 2, 2] } }])
  assert.deepEqual(got, { ...BASE, 'room:1': 7.42 + 3.1 })
  assert.deepEqual(uncounted(ledger(), replay(ledger(), review([{ op: 'add', handle: 'R9', to: 'room:1', member: { contrib: 3.1, bbox: [0, 0, 2, 2] } }]))), [
    { handle: 'C1', reason: 'symbol_like_unmatched' },
  ])
})

test('a new row can take objects that were dropped from another', () => {
  const got = quantities(ledger(), [
    { op: 'new_item', id: 'user:1', label: '检修口', kind: 'count', unit: '个' },
    { op: 'drop', handle: 'H1', from: 'blk:M1021', note: '图例框内样例' },
    { op: 'add', handle: 'H1', to: 'user:1', member: { contrib: 1, bbox: [0, 0, 1, 1] } },
  ])
  assert.deepEqual(got, { ...BASE, 'blk:M1021': 1, 'user:1': 1 })
})

test('undo plays back to the first numbers, row by row, and redo puts the step back', () => {
  const base = ledger()
  let history = emptyHistory(base)
  history = apply(base, history, { op: 'move', handle: 'H2', from: 'blk:M1021', to: 'blk:M1521' }).history
  history = apply(base, history, { op: 'drop', handle: 'R2', from: 'room:2' }).history
  assert.equal(history.review.ops.length, 2)
  const changed = quantities(base, history.review.ops)
  history = undo(undo(history))
  assert.deepEqual(quantities(base, history.review.ops), BASE)
  assert.deepEqual(undo(history), history)
  history = redo(redo(history))
  assert.deepEqual(quantities(base, history.review.ops), changed)
})

test('a new step clears what undo took off', () => {
  const base = ledger()
  let history = apply(base, emptyHistory(base), { op: 'drop', handle: 'H1', from: 'blk:M1021' }).history
  history = undo(history)
  history = apply(base, history, { op: 'drop', handle: 'H3', from: 'blk:M1521' }).history
  assert.deepEqual(history.undone, [])
  assert.deepEqual(redo(history), history)
})

test('adding an object that is already counted is refused and names its row', () => {
  const base = ledger()
  const { history, outcome } = apply(base, emptyHistory(base), { op: 'add', handle: 'H1', to: 'blk:M1521', member: { contrib: 1, bbox: [0, 0, 1, 1] } })
  assert.equal(outcome.status, 'rejected')
  assert.ok(outcome.status === 'rejected' && outcome.reason === 'already_counted')
  assert.deepEqual(outcome.status === 'rejected' && outcome.owners, ['blk:M1021'])
  assert.deepEqual(history.review.ops, [], 'a refused step is never saved')
})

test('steps that break a rule are refused and change nothing', () => {
  const cases: [ReviewOp, string][] = [
    [{ op: 'drop', handle: 'H3', from: 'blk:M1021' }, 'not_member'],
    [{ op: 'move', handle: 'H1', from: 'blk:M1021', to: 'blk:NOPE' }, 'unknown_item'],
    [{ op: 'move', handle: 'H1', from: 'blk:M1021', to: 'room:1' }, 'kind_mismatch'],
    [{ op: 'add', handle: 'X', to: 'blk:M1021', member: { contrib: 0, bbox: [0, 0, 1, 1] } }, 'bad_contrib'],
    [{ op: 'add', handle: 'X', to: 'room:1', member: { contrib: Number.POSITIVE_INFINITY, bbox: [0, 0, 1, 1] } }, 'bad_contrib'],
    [{ op: 'new_item', id: 'blk:M1021', label: 'again', kind: 'count' }, 'duplicate_item'],
  ]
  for (const [op, reason] of cases) {
    const reviewed = replay(ledger(), review([op]))
    const outcome = reviewed.outcomes[0]
    assert.ok(outcome.status === 'rejected' && outcome.reason === reason, `${op.op} should be refused as ${reason}`)
    assert.deepEqual(Object.fromEntries(reviewed.items.map((item) => [item.id, item.quantity])), BASE)
  }
})

test('a review for another version waits on objects that are gone, and still applies the rest', () => {
  const ops: ReviewOp[] = [
    { op: 'drop', handle: 'GONE', from: 'blk:M1021' },
    { op: 'move', handle: 'H2', from: 'blk:M1021', to: 'blk:M1521' },
  ]
  const reviewed = replay(ledger(), review(ops, 'sha256:old'))
  assert.equal(reviewed.stale, true)
  assert.deepEqual(reviewed.outcomes.map((outcome) => outcome.status), ['pending', 'applied'])
  assert.deepEqual(Object.fromEntries(reviewed.items.map((item) => [item.id, item.quantity])), { ...BASE, 'blk:M1021': 1, 'blk:M1521': 2 })
})

test('the same review for the same version does not wait, it refuses', () => {
  const reviewed = replay(ledger(), review([{ op: 'drop', handle: 'GONE', from: 'blk:M1021' }]))
  assert.equal(reviewed.stale, false)
  assert.ok(reviewed.outcomes[0].status === 'rejected')
})

test('without a known scale an area is never made up, but counts can still be changed', () => {
  const base = ledger({ scale_source: 'uncalibrated' })
  const reviewed = replay(base, review([
    { op: 'add', handle: 'R9', to: 'room:1', member: { contrib: 3.1, bbox: [0, 0, 2, 2] } },
    { op: 'add', handle: 'C1', to: 'blk:M1021', member: { contrib: 1, bbox: [0, 0, 1, 1] } },
  ]))
  assert.deepEqual(reviewed.outcomes.map((outcome) => outcome.status === 'rejected' ? outcome.reason : outcome.status), ['uncalibrated', 'applied'])
  const byId = Object.fromEntries(reviewed.items.map((item) => [item.id, item]))
  assert.equal(byId['room:1'].calibrated, false)
  assert.equal(byId['room:1'].quantity, 7.42)
  assert.equal(byId['blk:M1021'].calibrated, true)
  assert.equal(byId['blk:M1021'].quantity, 3)
  assert.equal(replay(ledger({ units: { name: 'Unitless', to_meters: null } }), null).items[2].calibrated, false)
})

test('block counts keep every placed block as a member and expose a short reading', () => {
  const instances = [
    { handle_hex: '2A3F', block_name: 'M1021', canonical_block: 'M1021', layer: 'A-DOOR', bbox: [0, 0, 1, 1] as [number, number, number, number], insert_handle_path: ['2A3F'] },
    { handle_hex: '2A40', block_name: '*U12', canonical_block: 'M1021', layer: 'A-DOOR', bbox: [2, 0, 3, 1] as [number, number, number, number], insert_handle_path: ['1C0', '2A40'] },
    { handle_hex: '2A41', block_name: 'M1521', canonical_block: null, bbox: null },
  ]
  const base = blockLedger({
    fingerprint: 'sha256:a', layout: 'Model', units: { name: 'Meters', to_meters: 1 }, scale_source: 'dim_consensus',
    counts: [{ block: 'M1021', count: 2 }, { block: 'M1521', count: 1 }], instances,
  })
  assert.deepEqual(base.items[0].members.map((one) => one.handle), ['2A3F', '2A40'])
  assert.deepEqual(base.items[0].members[1].insert_path, ['1C0', '2A40'])
  assert.equal(base.items[0].members[0].insert_path, undefined)
  // A placed block without a box cannot be shown, so its row must not pass as complete.
  assert.deepEqual(checkLedger(base), [{ code: 'sum_mismatch', item: 'blk:M1521', quantity: 1, sum: 0 }])
})
