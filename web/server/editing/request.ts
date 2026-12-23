import { MAX_TARGETS, MAX_TEXT, type AddAction, type ChangeAction, type EditRequest, type EditTarget, type Shape, type Vec } from '../../shared/types.ts'
import { CliError } from '../cli/run.ts'

/** What a request claims to be, before it is checked. */
type Raw = Record<string, unknown>

const isRaw = (value: unknown): value is Raw => typeof value === 'object' && value !== null && !Array.isArray(value)
const isNumber = (value: unknown): value is number => Number.isFinite(value)
const isSize = (value: unknown): value is number => isNumber(value) && value > 0
const isVec = (value: unknown): value is Vec => Array.isArray(value) && value.length === 2 && value.every(isNumber)
const isList = <T>(value: unknown, fits: (item: unknown) => item is T): value is T[] => Array.isArray(value) && value.every(fits)

/** Copies only the known fields, so nothing else reaches the CLI. */
function parseShape(raw: unknown): Shape | null {
  if (!isRaw(raw)) return null
  const { type, from, to, points, bulges, closed, center, radius, start_deg, end_deg, at, value, height, rotation_deg } = raw
  if (type === 'line' && isVec(from) && isVec(to)) return { type, from, to }
  if (type === 'polyline' && isList(points, isVec) && isList(bulges, isNumber) && points.length > 1 && bulges.length === points.length) {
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
  if (typeof layer !== 'string' || layer === '' || !Array.isArray(shapes) || shapes.length === 0) return null
  const known = shapes.flatMap((shape) => parseShape(shape) ?? [])
  return known.length === shapes.length ? { op: 'add', layer, shapes: known } : null
}

function parseChange({ op, delta }: Raw): ChangeAction | null {
  if (op === 'delete') return { op }
  return (op === 'move' || op === 'copy') && isVec(delta) ? { op, delta } : null
}

const parseTargets = (value: unknown): EditTarget[] =>
  (Array.isArray(value) ? value : []).flatMap((item: unknown) =>
    isRaw(item) && typeof item.handle_hex === 'string' && /^[0-9A-F]{1,16}$/i.test(item.handle_hex) && typeof item.etype === 'string'
      ? [{ handle_hex: item.handle_hex, etype: item.etype, block: typeof item.block === 'string' ? item.block : undefined }]
      : [],
  )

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
