import type { Box } from './types.ts'

/**
 * The takeoff as rows and the objects that make up each row (#867).
 *
 * A number in a takeoff is only worth quoting when every part of it can be pointed at on the drawing. So a row never
 * holds a bare total: it holds its members, and its quantity must be the sum of what they add. The person's own changes
 * (add, take out, move to another row, a new row) never touch the drawing. They are a list of steps kept beside it, and
 * the result is always worked out again from the first row by playing those steps in order. Undo takes the last step off.
 */
export const LEDGER_SCHEMA = 'takeoff-ledger/v1'
export const REVIEW_SCHEMA = 'takeoff-review/v1'

export type ItemKind = 'count' | 'length' | 'area'
export type ItemSource = 'block_count' | 'symbol_legend' | 'symbol_cluster' | 'room' | 'layer_length' | 'user'

/** One object that adds to a row. Inside a block, `insert_path` starts with the outermost INSERT. */
export type LedgerMember = {
  handle: string
  contrib: number
  bbox: Box
  layer?: string
  confidence?: number
  insert_path?: string[]
}

export type LedgerItem = {
  /** Where the row comes from and its own key, such as `blk:M1021`. It stays the same between two readings of one drawing. */
  id: string
  kind: ItemKind
  label: string
  unit?: string
  source: ItemSource
  quantity: number
  members: LedgerMember[]
}

export type LedgerUnits = { name: string; to_meters: number | null }

export type TakeoffLedger = {
  schema: typeof LEDGER_SCHEMA
  /** Ties the review to one version of the drawing. */
  doc_fingerprint: string
  layout: string
  units: LedgerUnits
  scale_source: string
  items: LedgerItem[]
  /** Objects that look like they should be counted but are in no row. */
  unassigned_candidates: { handle: string; reason: string; bbox?: Box }[]
}

type Signed = { author?: string; at?: string; note?: string }
export type NewMember = Omit<LedgerMember, 'handle'>
export type ReviewOp =
  | ({ op: 'add'; handle: string; to: string; member: NewMember } & Signed)
  | ({ op: 'drop'; handle: string; from: string } & Signed)
  | ({ op: 'move'; handle: string; from: string; to: string } & Signed)
  | ({ op: 'new_item'; id: string; label: string; kind: ItemKind; unit?: string } & Signed)

export type TakeoffReview = { schema: typeof REVIEW_SCHEMA; doc_fingerprint: string; ops: ReviewOp[] }

export type RejectReason =
  | 'unknown_item'
  | 'duplicate_item'
  | 'already_counted'
  | 'not_member'
  | 'kind_mismatch'
  | 'bad_contrib'
  | 'uncalibrated'
/** `pending` is only for a review written for another version of the drawing: the step waits for the person. */
export type OpOutcome =
  | { index: number; op: ReviewOp; status: 'applied' }
  | { index: number; op: ReviewOp; status: 'rejected'; reason: RejectReason; owners?: string[] }
  | { index: number; op: ReviewOp; status: 'pending'; reason: 'handle_missing' }

export type ReviewedItem = Omit<LedgerItem, 'quantity'> & {
  /** What the drawing gave before any change. */
  baseline: number
  quantity: number
  delta: number
  /** A step changed this row. */
  touched: boolean
  /** False for a length or an area on a drawing without a known scale: its number must not be quoted. */
  calibrated: boolean
}

export type Reviewed = {
  items: ReviewedItem[]
  outcomes: OpOutcome[]
  /** The review was written for another version of the drawing. */
  stale: boolean
  /** Every row that each object adds to. More than one row means it is counted twice. */
  owners: Map<string, string[]>
}

export type LedgerProblem =
  | { code: 'sum_mismatch'; item: string; quantity: number; sum: number }
  | { code: 'missing_handle'; item: string }
  | { code: 'bad_bbox'; item: string; handle: string }
  | { code: 'bad_contrib'; item: string; handle: string }
  | { code: 'duplicate_item'; item: string }
  | { code: 'double_counted'; handle: string; items: string[] }

const sumOf = (members: readonly { contrib: number }[]) => members.reduce((total, member) => total + member.contrib, 0)
/** The same tolerance for every size: one part in a billion of the row. */
export const sameQuantity = (a: number, b: number) => Math.abs(a - b) <= 1e-9 * Math.max(1, Math.abs(a), Math.abs(b))
const goodBox = (box: Box | undefined) =>
  Array.isArray(box) && box.length === 4 && box.every(Number.isFinite) && box[0] <= box[2] && box[1] <= box[3]
const goodContrib = (kind: ItemKind, contrib: number) =>
  Number.isFinite(contrib) && (kind === 'count' ? contrib > 0 : contrib >= 0)

/** A length or an area is a real size only when the drawing's unit and scale are known. */
export const isCalibrated = (ledger: Pick<TakeoffLedger, 'units' | 'scale_source'>) =>
  ledger.units.to_meters !== null && ledger.scale_source !== 'uncalibrated'

function ownersIn(items: readonly Pick<LedgerItem, 'id' | 'members'>[]): Map<string, string[]> {
  const owners = new Map<string, string[]>()
  for (const item of items) {
    for (const { handle } of item.members) {
      const list = owners.get(handle)
      if (!list) owners.set(handle, [item.id])
      else if (!list.includes(item.id)) list.push(item.id)
    }
  }
  return owners
}

/** Everything that makes a ledger untrustworthy. An empty list means every row can be pointed at in full. */
export function checkLedger(ledger: TakeoffLedger): LedgerProblem[] {
  const problems: LedgerProblem[] = []
  const ids = new Set<string>()
  for (const item of ledger.items) {
    if (ids.has(item.id)) problems.push({ code: 'duplicate_item', item: item.id })
    ids.add(item.id)
    for (const member of item.members) {
      if (!member.handle) problems.push({ code: 'missing_handle', item: item.id })
      else if (!goodBox(member.bbox)) problems.push({ code: 'bad_bbox', item: item.id, handle: member.handle })
      if (!goodContrib(item.kind, member.contrib)) problems.push({ code: 'bad_contrib', item: item.id, handle: member.handle })
    }
    const sum = sumOf(item.members)
    if (!sameQuantity(sum, item.quantity)) problems.push({ code: 'sum_mismatch', item: item.id, quantity: item.quantity, sum })
  }
  for (const [handle, items] of ownersIn(ledger.items)) {
    if (items.length > 1) problems.push({ code: 'double_counted', handle, items })
  }
  return problems
}

type Row = { base: LedgerItem; members: LedgerMember[]; touched: boolean }

/**
 * Plays the person's steps over what the drawing gave, in order. This is the only way a number changes, so working it
 * out again and undoing are the same thing as playing again. A step that would break a rule is refused and changes
 * nothing; a step about an object that the new version of the drawing no longer has waits, and is never dropped quietly.
 */
export function replay(ledger: TakeoffLedger, review: TakeoffReview | null): Reviewed {
  const stale = review !== null && review.doc_fingerprint !== ledger.doc_fingerprint
  const calibrated = isCalibrated(ledger)
  const rows = new Map<string, Row>()
  for (const item of ledger.items) {
    if (!rows.has(item.id)) rows.set(item.id, { base: item, members: [...item.members], touched: false })
  }
  const known = new Set<string>([
    ...ledger.items.flatMap((item) => item.members.map((member) => member.handle)),
    ...ledger.unassigned_candidates.map((candidate) => candidate.handle),
  ])
  const owners = ownersIn(ledger.items)
  const own = (handle: string, id: string) => owners.set(handle, [...(owners.get(handle) ?? []), id])
  const disown = (handle: string, id: string) => {
    const rest = (owners.get(handle) ?? []).filter((owner) => owner !== id)
    if (rest.length > 0) owners.set(handle, rest)
    else owners.delete(handle)
  }

  const outcomes = (review?.ops ?? []).map((op, index): OpOutcome => {
    const refuse = (reason: RejectReason, extra: { owners?: string[] } = {}): OpOutcome => ({ index, op, status: 'rejected', reason, ...extra })
    if (op.op === 'new_item') {
      if (rows.has(op.id)) return refuse('duplicate_item')
      const base: LedgerItem = { id: op.id, kind: op.kind, label: op.label, unit: op.unit, source: 'user', quantity: 0, members: [] }
      rows.set(op.id, { base, members: [], touched: true })
      return { index, op, status: 'applied' }
    }
    if (stale && !known.has(op.handle)) return { index, op, status: 'pending', reason: 'handle_missing' }
    if (op.op === 'add') {
      const to = rows.get(op.to)
      if (!to) return refuse('unknown_item')
      const current = owners.get(op.handle)
      if (current) return refuse('already_counted', { owners: [...current] })
      if (to.base.kind !== 'count' && !calibrated) return refuse('uncalibrated')
      if (!goodContrib(to.base.kind, op.member.contrib) || !goodBox(op.member.bbox)) return refuse('bad_contrib')
      to.members.push({ ...op.member, handle: op.handle })
      to.touched = true
      own(op.handle, op.to)
      return { index, op, status: 'applied' }
    }
    const from = rows.get(op.from)
    if (!from) return refuse('unknown_item')
    const at = from.members.findIndex((member) => member.handle === op.handle)
    if (at < 0) return refuse('not_member')
    if (op.op === 'move') {
      const to = rows.get(op.to)
      if (!to) return refuse('unknown_item')
      if (to.base.kind !== from.base.kind) return refuse('kind_mismatch')
      if (owners.get(op.handle)?.includes(op.to)) return refuse('already_counted', { owners: [...(owners.get(op.handle) ?? [])] })
      to.members.push(from.members[at])
      to.touched = true
      own(op.handle, op.to)
    }
    from.members.splice(at, 1)
    from.touched = true
    disown(op.handle, op.from)
    return { index, op, status: 'applied' }
  })

  const items = [...rows.values()].map(({ base, members, touched }): ReviewedItem => {
    const quantity = touched ? sumOf(members) : base.quantity
    return {
      id: base.id, kind: base.kind, label: base.label, unit: base.unit, source: base.source, members,
      baseline: base.quantity,
      quantity,
      delta: quantity - base.quantity,
      touched,
      calibrated: base.kind === 'count' || calibrated,
    }
  })
  return { items, outcomes, stale, owners }
}

/** The rows that each object adds to, and how much. This answers “what is this counted in?” for a click on the drawing. */
export function rowsOf(reviewed: Reviewed, handle: string): { item: string; label: string; contrib: number }[] {
  return (reviewed.owners.get(handle) ?? []).flatMap((id) => {
    const item = reviewed.items.find((row) => row.id === id)
    const member = item?.members.find((one) => one.handle === handle)
    return item && member ? [{ item: id, label: item.label, contrib: member.contrib }] : []
  })
}

/** Objects in more than one row. */
export const doubleCounted = (reviewed: Reviewed) => [...reviewed.owners].filter(([, items]) => items.length > 1).map(([handle, items]) => ({ handle, items }))

/** Objects that look countable but are still in no row after the person's steps. */
export const uncounted = (ledger: TakeoffLedger, reviewed: Reviewed) =>
  ledger.unassigned_candidates.filter((candidate) => !reviewed.owners.has(candidate.handle))

/** The steps kept beside the drawing, with what undo took off so that redo can put it back. */
export type ReviewHistory = { review: TakeoffReview; undone: ReviewOp[] }

export const emptyHistory = (ledger: TakeoffLedger): ReviewHistory => ({
  review: { schema: REVIEW_SCHEMA, doc_fingerprint: ledger.doc_fingerprint, ops: [] },
  undone: [],
})

/** Keeps a step only when it applies, so a refused step never ends up in the saved review. */
export function apply(ledger: TakeoffLedger, history: ReviewHistory, op: ReviewOp): { history: ReviewHistory; outcome: OpOutcome } {
  const review = { ...history.review, ops: [...history.review.ops, op] }
  const outcome = replay(ledger, review).outcomes[review.ops.length - 1]
  return outcome.status === 'applied' ? { history: { review, undone: [] }, outcome } : { history, outcome }
}

export function undo(history: ReviewHistory): ReviewHistory {
  const last = history.review.ops.at(-1)
  if (!last) return history
  return { review: { ...history.review, ops: history.review.ops.slice(0, -1) }, undone: [...history.undone, last] }
}

export function redo(history: ReviewHistory): ReviewHistory {
  const next = history.undone.at(-1)
  if (!next) return history
  return { review: { ...history.review, ops: [...history.review.ops, next] }, undone: history.undone.slice(0, -1) }
}

/** One placed block as `measure --instances` gives it. */
export type BlockInstance = {
  handle_hex: string
  block_name: string
  canonical_block?: string | null
  layer?: string
  bbox: Box | null
  insert_handle_path?: readonly string[]
}

/**
 * Block counts as rows. Each row keeps the count that `measure` gave, and its members are the placed blocks that were
 * found, so a row whose blocks were not all found fails `checkLedger` instead of looking smaller than it is.
 */
export function blockLedger(input: {
  fingerprint: string
  layout: string
  units: LedgerUnits
  scale_source: string
  counts: readonly { block: string; count: number }[]
  instances: readonly BlockInstance[]
}): TakeoffLedger {
  const byName = new Map<string, LedgerMember[]>()
  for (const instance of input.instances) {
    if (!instance.bbox) continue
    const name = instance.canonical_block || instance.block_name
    const member: LedgerMember = { handle: instance.handle_hex, contrib: 1, bbox: instance.bbox, layer: instance.layer }
    if (instance.insert_handle_path && instance.insert_handle_path.length > 1) member.insert_path = [...instance.insert_handle_path]
    byName.set(name, [...(byName.get(name) ?? []), member])
  }
  return {
    schema: LEDGER_SCHEMA,
    doc_fingerprint: input.fingerprint,
    layout: input.layout,
    units: input.units,
    scale_source: input.scale_source,
    items: input.counts.map(({ block, count }) => ({
      id: `blk:${block}`, kind: 'count', label: block, source: 'block_count', quantity: count, members: byName.get(block) ?? [],
    })),
    unassigned_candidates: [],
  }
}
