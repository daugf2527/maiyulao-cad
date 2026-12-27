import {
  LINE_WEIGHTS, MAX_CELLS, MAX_LONG_TEXT, MAX_TARGETS, type AddAction, type ChangeAction, type Cut, type ExtendAction, type EditAction,
  type EditRequest, type EditTarget, type OwnLook, type Settings,
} from '../../shared/types.ts'
import { CliError } from '../cli/run.ts'
import { isName } from '../names.ts'
import { isCount, isHandle, isLine, isList, isNumber, isOneOf, isPair, isRaw, isSize, isVec, type Raw } from './checks.ts'
import { parseShape } from './shape.ts'

const lookFits = ({ color, linetype, lineweight }: Raw) => ({
  color: Number.isInteger(color) && Number(color) >= 1 && Number(color) <= 255,
  linetype: isName(linetype),
  lineweight: typeof lineweight === 'number' && LINE_WEIGHTS.includes(lineweight),
})
/** The values that are there, or null when one of them does not fit. */
function given<T extends object>(raw: Raw, fits: Record<keyof T, boolean>): T | null {
  const names = Object.keys(fits).filter((name) => raw[name] !== undefined)
  return names.every((name) => fits[name as keyof T]) ? (Object.fromEntries(names.map((name) => [name, raw[name]])) as T) : null
}

function parseAdd(raw: Raw): AddAction | null {
  const { layer, shapes } = raw
  const look = given<OwnLook>(raw, lookFits(raw))
  if (!look || !isName(layer) || !Array.isArray(shapes) || shapes.length === 0) return null
  const known = shapes.flatMap((shape) => parseShape(shape) ?? [])
  return known.length === shapes.length ? { op: 'add', layer, ...look, shapes: known } : null
}

/** Far more texts than one block has. */
const MAX_FIELDS = 1000
/** The new texts of a block, by tag. They may be empty. */
function isFields(value: unknown): value is Record<string, string> {
  const fields = isRaw(value) ? Object.entries(value) : []
  return fields.length > 0 && fields.length <= MAX_FIELDS && fields.every(([tag, text]) => isName(tag) && isLine(text))
}

/** Every value that is there must fit, and there must be one. The CLI changes the texts of a block only on their own. */
function parseSettings(raw: Raw): Settings | null {
  const { layer, value, attributes } = raw
  const settings = given<Settings>(raw, {
    ...lookFits(raw),
    layer: isName(layer),
    value: typeof value === 'string' && value.trim() !== '' && value.length <= MAX_LONG_TEXT,
    attributes: isFields(attributes),
  })
  const count = Object.keys(settings ?? {}).length
  return count === 0 || (settings?.attributes && count > 1) ? null : settings
}

const parseExtend = ({ to, end }: Raw): ExtendAction | null => (isHandle(to) && isOneOf(end, ['start', 'end']) ? { op: 'extend', to, end } : null)
function parseCut(raw: unknown): Cut | null {
  if (!isRaw(raw) || !isHandle(raw.handle_hex)) return null
  const { op, handle_hex, at, to, across, pick } = raw
  if (op === 'delete') return { op, handle_hex }
  if (op === 'break') return isVec(at) && isVec(to) ? { op, handle_hex, at, to } : null
  if (op === 'trim') return isPair(across) && isVec(pick) ? { op, handle_hex, across, pick } : null
  const extend = op === 'extend' ? parseExtend(raw) : null
  return extend && { ...extend, handle_hex }
}

/** Copies only the known fields here too. */
function parseChange(raw: Raw): ChangeAction | null {
  const { op, delta, center, angle_deg, factor, copy_at, axis, keep_source, rows, cols, spacing, items, step_deg } = raw
  const { distance, distance2, side, to, at, tolerance, radius, picks, cuts } = raw
  const copy = isVec(copy_at) ? { copy_at } : {}
  switch (op) {
    case 'draw_order': {
      const { below } = raw
      if (below === undefined) return isOneOf(to, ['front', 'back'] as const) ? { op, to } : null
      return to === undefined && isList(below, isHandle) && below.length > 0 ? { op, below } : null
    }
    case 'delete':
      return { op }
    case 'set': {
      const settings = parseSettings(raw)
      return settings && { op, ...settings }
    }
    case 'move':
    case 'copy':
      return isVec(delta) ? { op, delta } : null
    case 'rotate':
      return isVec(center) && isNumber(angle_deg) ? { op, center, angle_deg, ...copy } : null
    case 'scale':
      return isVec(center) && isSize(factor) ? { op, center, factor, ...copy } : null
    case 'mirror':
      return isPair(axis) ? { op, axis, keep_source: keep_source === true } : null
    case 'array':
      return isCount(rows) && isCount(cols) && rows * cols <= MAX_CELLS && isVec(spacing) ? { op, rows, cols, spacing } : null
    case 'polar':
      return isVec(center) && isCount(items) && isNumber(step_deg) ? { op, center, items, step_deg } : null
    case 'offset':
      return isSize(distance) && isOneOf(side, ['left', 'right', 'inside', 'outside']) ? { op, distance, side } : null
    case 'extend':
      return parseExtend(raw)
    case 'cuts': {
      const known = Array.isArray(cuts) ? cuts.flatMap((cut) => parseCut(cut) ?? []) : []
      return known.length > 0 && known.length === (cuts as unknown[]).length ? { op, cuts: known } : null
    }
    case 'break':
      return isVec(at) ? { op, at, ...(isVec(to) ? { to } : {}) } : null
    case 'join':
      return isNumber(tolerance) ? { op, tolerance } : null
    case 'fillet':
      return isNumber(radius) && radius >= 0 && isPair(picks) ? { op, radius, picks } : null
    case 'chamfer':
      return isSize(distance) && isSize(distance2) && isPair(picks) ? { op, distance, distance2, picks } : null
    default:
      return null
  }
}

const isTarget = (item: unknown): item is EditTarget =>
  isRaw(item) && isHandle(item.handle_hex) && isName(item.etype) && (item.block === undefined || isName(item.block))
/** One wrong object makes the whole request wrong. Leaving it out would change something else than what was asked. */
const parseTargets = (value: unknown): EditTarget[] =>
  isList(value, isTarget) ? value.map(({ handle_hex, etype, block }) => ({ handle_hex, etype, block })) : []

function countOf(action: EditAction, targets: EditTarget[]): number {
  if (action.op === 'add') return action.shapes.length
  if (action.op === 'draw_order' && 'below' in action) return Math.max(targets.length, action.below.length)
  return action.op === 'cuts' ? Math.max(action.cuts.length, targets.length) : targets.length
}
/** Check the two selections together. A cut can only name a target, a reference must be separate. */
function isAboutTargets(action: ChangeAction, targets: EditTarget[]): boolean {
  if (action.op === 'draw_order') {
    // A different spelling of the same hex handle still refers to the same object.
    const all = [...targets.map(({ handle_hex }) => handle_hex), ...('below' in action ? action.below : [])]
    return new Set(all.map((id) => id.toUpperCase().replace(/^0+/, ''))).size === all.length
  }
  const chosen = new Set(targets.map(({ handle_hex }) => handle_hex))
  return action.op !== 'cuts' || action.cuts.every(({ handle_hex }) => chosen.has(handle_hex))
}

/** Checks everything the page sends before it goes to the CLI. */
export function parseEdit(body: unknown): EditRequest {
  const raw = isRaw(body) && isRaw(body.action) ? body.action : {}
  const action = raw.op === 'add' ? parseAdd(raw) : parseChange(raw)
  const targets = action?.op === 'add' ? [] : parseTargets(isRaw(body) ? body.targets : undefined)
  if (!action || (action.op !== 'add' && (targets.length === 0 || !isAboutTargets(action, targets)))) throw new CliError('BAD_EDIT', 'That change is not valid.')
  if (countOf(action, targets) > MAX_TARGETS) throw new CliError('EDIT_TOO_MANY', 'That is too many objects for one change.')
  return { action, targets }
}
