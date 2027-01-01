/**
 * Turns what a drawing script made (`Drawing.toSpec()`) into the steps that `readStep` takes. Nothing is dropped in
 * silence: what cannot be drawn is refused with the reason for the AI, and what is left away is named.
 */
import { distance, plus, toPoint, toVec } from '../../../shared/sizes.ts'
import { CliError, type Json } from '../../cli/run.ts'
import { isRaw, isVec } from '../../editing/checks.ts'
import type { Refusal } from './draft.ts'

/** What an object can have of its own. The page draws everything with the look of its layer. */
const LOOK = ['color', 'linetype', 'lineweight', 'transparency', 'linetype_scale']
/** What each kind may have beside `type` and `layer`. `id` only names it for edits, and those are refused as a whole. */
const KEYS: Record<string, string[]> = {
  line: ['from', 'to'],
  polyline: ['points', 'closed', 'bulges'],
  circle: ['center', 'radius'],
  arc: ['center', 'radius', 'start_deg', 'end_deg'],
  ellipse: ['center', 'major_axis', 'ratio'],
  text: ['at', 'value', 'height', 'rotation_deg', 'justify'],
  mtext: ['at', 'value', 'height', 'width', 'rotation_deg'],
  hatch: ['points', 'bulges', 'holes', 'hole_bulges', 'pattern', 'pattern_scale', 'pattern_angle', 'double', 'associative'],
  dimension: ['from', 'to', 'mode', 'axis', 'offset', 'dim_line_point', 'style'],
}
/** The other lists of a spec that only add things this draft cannot have. */
const OTHER = { blocks: 'block definitions', linetypes: 'new line types', dimension_styles: 'new dimension styles', text_styles: 'new text styles', layouts: 'new layouts' }

/** A layer that a script only draws on is in the spec too, but with nothing that it asked for. */
const isNewLook = ({ name, color, ...more }: Json, used: Set<unknown>) => !used.has(name) || (color !== undefined && color !== 7) || Object.keys(more).length > 0

export type Converted = { raws: Json[]; refused: Refusal[]; leftOut: string[] }

/**
 * Where the dimension line goes for an `offset`, as the CLI places it: beside the first point for `axis` (`linear` in
 * dimensions.rs), and to the left of the line from `from` to `to`, counted from `to`, for the real distance
 * (`set_offset` of acadrust, which `dimension` in dimensions.rs calls).
 */
function lineAt(from: [number, number], to: [number, number], axis: unknown, offset: number): [number, number] {
  if (axis === 'x') return [to[0], from[1] + offset]
  if (axis === 'y') return [from[0] + offset, to[1]]
  const [a, b] = [toPoint(from), toPoint(to)]
  const length = distance(a, b)
  return toVec(plus(b, [(a.y - b.y) / length, (b.x - a.x) / length], offset))
}

/** A step, or why the object cannot be one. */
function dimensionStep({ mode, from, to, axis, offset, dim_line_point: through, style }: Json): Json | string {
  if (mode !== 'linear' && mode !== 'aligned') return `A ${String(mode)} dimension cannot be drawn here. Only linearDim and alignedDim can.`
  if (mode === 'linear' && axis !== 'x' && axis !== 'y') return 'A linear dimension needs axis "x" or "y". For the real distance, use alignedDim.'
  const along = mode === 'linear' ? axis : undefined
  let at = through
  if (at === undefined) {
    if (!isVec(from) || !isVec(to) || typeof offset !== 'number' || !Number.isFinite(offset) || offset === 0 || (from[0] === to[0] && from[1] === to[1])) {
      return 'A dimension needs two different points, and an offset other than 0 or a dim_line_point.'
    }
    at = lineAt(from, to, along, offset)
  }
  return { from, to, line_at: at, ...(along !== undefined && { axis: along }), ...(style !== undefined && { style }) }
}

function hatchStep({ points, bulges, holes, hole_bulges, pattern, pattern_scale, pattern_angle, double }: Json): Json | string {
  if (double === true) return 'A double hatch cannot be drawn here.'
  if (pattern === undefined && (pattern_scale !== undefined || pattern_angle !== undefined)) return 'A hatch with a scale or an angle needs a pattern, such as ANSI31.'
  // The CLI fills solid without a pattern (`pattern` in properties.rs).
  const name = typeof pattern === 'string' ? pattern.trim().toUpperCase() : (pattern ?? 'SOLID')
  return { points, bulges, holes, hole_bulges, pattern: name, pattern_scale, pattern_angle }
}

/** One object of the spec. `left` gets the names of what was left away. */
function stepOf(entity: Json, left: Set<string>): Json | string {
  const { type, layer, id: _, ...rest } = entity
  const allowed = typeof type === 'string' && Object.hasOwn(KEYS, type) ? KEYS[type]! : undefined
  if (!allowed) return `A ${String(type)} cannot be drawn here. Draw with line, rect, polyline, circle, arc, ellipse, text, mtext, hatch, linearDim and alignedDim.`
  const given: Json = {}
  const unknown: string[] = []
  for (const [key, value] of Object.entries(rest)) {
    if (value === undefined || value === null) continue
    if (LOOK.includes(key)) left.add(key)
    else if ((type === 'text' || type === 'mtext') && key === 'style') left.add('text style')
    else if (allowed.includes(key)) given[key] = value
    else unknown.push(key)
  }
  if (unknown.length > 0) return `A ${type} with ${unknown.join(', ')} cannot be drawn here. ${type === 'hatch' ? 'Give its outline as points, with bulges for round parts.' : type === 'ellipse' ? 'Only a whole ellipse can. Use an arc or a polyline for a part.' : 'Leave it out.'}`
  if (type === 'mtext' && given.rotation_deg !== undefined && given.rotation_deg !== 0) return 'A turned mtext cannot be drawn here. Use text for turned words.'
  const step = type === 'dimension' ? dimensionStep(given) : type === 'hatch' ? hatchStep(given) : given
  if (typeof step === 'string') return step
  // An mtext has no turn, and 0 is what it has without one.
  if (type === 'mtext') delete step.rotation_deg
  return { type, ...(layer !== undefined && { layer }), ...step }
}

export function convert(spec: unknown): Converted {
  if (!isRaw(spec) || !Array.isArray(spec.entities)) throw new CliError('SCRIPT', 'The script gave no drawing. Draw on `d`, and do not replace it.')
  // These change what is drawn already, so without them the drawing would not be the one that was meant.
  const operations = Array.isArray(spec.operations) ? (spec.operations as Json[]) : []
  if (operations.length > 0) {
    const names = [...new Set(operations.map(({ op }) => String(op)))].join(', ')
    throw new CliError('SCRIPT', `${names} cannot be used here, so nothing was drawn. Work out the final shapes in the script: bulges for round corners, loops for copies.`)
  }
  const raws: Json[] = []
  const refused: Refusal[] = []
  const left = new Set<string>()
  for (const entity of spec.entities as unknown[]) {
    const step = isRaw(entity) ? stepOf(entity, left) : 'Each object needs a type.'
    if (typeof step === 'string') refused.push({ step: entity, why: step })
    else raws.push(step)
  }
  for (const [key, name] of Object.entries(OTHER)) if (Array.isArray(spec[key]) && spec[key].length > 0) left.add(name)
  const used = new Set((spec.entities as unknown[]).map((entity) => (isRaw(entity) ? entity.layer : undefined)))
  if (Array.isArray(spec.layers) && spec.layers.some((layer) => isRaw(layer) && isNewLook(layer, used))) left.add('new layers and changes to layers')
  return { raws, refused, leftOut: [...left] }
}
