import {
  LINE_WEIGHTS, MAX_CELLS, MAX_LONG_TEXT, MAX_POINTS, MAX_TARGETS, MAX_TEXT, type AddAction, type ChangeAction, type EditRequest,
  type EditTarget, type Settings, type Shape, type Vec,
} from '../../shared/types.ts'
import { CliError } from '../cli/run.ts'
import { isName } from '../names.ts'

/** What a request claims to be, before it is checked. */
type Raw = Record<string, unknown>

const isRaw = (value: unknown): value is Raw => typeof value === 'object' && value !== null && !Array.isArray(value)
const isNumber = (value: unknown): value is number => Number.isFinite(value)
const isSize = (value: unknown): value is number => isNumber(value) && value > 0
const isVec = (value: unknown): value is Vec => Array.isArray(value) && value.length === 2 && value.every(isNumber)
const isPair = (value: unknown): value is [Vec, Vec] => Array.isArray(value) && value.length === 2 && value.every(isVec)
const isHandle = (value: unknown): value is string => typeof value === 'string' && /^[0-9A-F]{1,16}$/i.test(value)
const isCount = (value: unknown): value is number => Number.isInteger(value) && Number(value) >= 1 && Number(value) <= MAX_CELLS
const isOneOf = <T extends string>(value: unknown, choices: T[]): value is T => choices.some((choice) => choice === value)
const isList = <T>(value: unknown, fits: (item: unknown) => item is T): value is T[] => Array.isArray(value) && value.every(fits)

/** Copies only the known fields, so nothing else reaches the CLI. */
function parseShape(raw: unknown): Shape | null {
  if (!isRaw(raw)) return null
  const { type, from, to, points, bulges, closed, center, radius, start_deg, end_deg, at, value, height, rotation_deg } = raw
  if (type === 'line' && isVec(from) && isVec(to)) return { type, from, to }
  if (type === 'polyline' && isList(points, isVec) && isList(bulges, isNumber) && points.length > 1 && points.length <= MAX_POINTS && bulges.length === points.length) {
    return { type, points, bulges, closed: closed === true }
  }
  if (type === 'circle' && isVec(center) && isSize(radius)) return { type, center, radius }
  if (type === 'arc' && isVec(center) && isSize(radius) && isNumber(start_deg) && isNumber(end_deg)) {
    return { type, center, radius, start_deg, end_deg }
  }
  if (type === 'text' && isVec(at) && isSize(height) && isNumber(rotation_deg) && typeof value === 'string' && value !== '' && value.length <= MAX_TEXT) {
    return { type, at, value, height, rotation_deg }
  }
  return null
}

function parseAdd({ layer, shapes }: Raw): AddAction | null {
  if (!isName(layer) || !Array.isArray(shapes) || shapes.length === 0) return null
  const known = shapes.flatMap((shape) => parseShape(shape) ?? [])
  return known.length === shapes.length ? { op: 'add', layer, shapes: known } : null
}

/** Every value that is there must fit, and there must be one. */
function parseSettings({ layer, color, linetype, lineweight, value }: Raw): Settings | null {
  const fits = {
    layer: isName(layer),
    color: Number.isInteger(color) && Number(color) >= 1 && Number(color) <= 255,
    linetype: isName(linetype),
    lineweight: typeof lineweight === 'number' && LINE_WEIGHTS.includes(lineweight),
    value: typeof value === 'string' && value.trim() !== '' && value.length <= MAX_LONG_TEXT,
  }
  const given = Object.entries({ layer, color, linetype, lineweight, value }).filter(([, one]) => one !== undefined)
  return given.length > 0 && given.every(([name]) => fits[name as keyof Settings]) ? Object.fromEntries(given) : null
}

/** Copies only the known fields here too. */
function parseChange(raw: Raw): ChangeAction | null {
  const { op, delta, center, angle_deg, factor, copy_at, axis, keep_source, rows, cols, spacing, items, step_deg } = raw
  const { distance, distance2, side, against, pick, to, end, at, tolerance, radius, picks } = raw
  const copy = isVec(copy_at) ? { copy_at } : {}
  switch (op) {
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
    case 'trim':
      return isList(against, isHandle) && against.length <= MAX_TARGETS && isVec(pick) ? { op, against, pick } : null
    case 'extend':
      return isHandle(to) && isOneOf(end, ['start', 'end']) ? { op, to, end } : null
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

/** Checks everything the page sends before it goes to the CLI. */
export function parseEdit(body: unknown): EditRequest {
  const raw = isRaw(body) && isRaw(body.action) ? body.action : {}
  const action = raw.op === 'add' ? parseAdd(raw) : parseChange(raw)
  const targets = action?.op === 'add' ? [] : parseTargets(isRaw(body) ? body.targets : undefined)
  if (!action || (action.op !== 'add' && targets.length === 0)) throw new CliError('BAD_EDIT', 'That change is not valid.')
  const total = action.op === 'add' ? action.shapes.length : targets.length
  if (total > MAX_TARGETS) throw new CliError('EDIT_TOO_MANY', 'That is too many objects for one change.')
  return { action, targets }
}
