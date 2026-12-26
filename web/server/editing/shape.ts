import { HATCH_PATTERNS, JUSTIFIES, MAX_FILL_HOLES, MAX_FILL_POINTS, MAX_LEADER_POINTS, MAX_POINTS, type Dimension, type Shape, type Vec } from '../../shared/types.ts'
import { isName } from '../names.ts'
import { isLine, isList, isLongText, isNumber, isOneOf, isRaw, isSize, isVec, type Raw } from './checks.ts'

/** The points of a line and how it bends after each of them. */
const isRing = (points: unknown, bulges: unknown): points is Vec[] =>
  isList(points, isVec) && isList(bulges, isNumber) && points.length > 1 && points.length <= MAX_POINTS && bulges.length === points.length

function parseDimension(raw: Raw): Dimension | null {
  const { mode, from, to, text_middle_point, style, axis, dim_line_point, offset, vertex } = raw
  if (!isVec(from) || !isVec(to) || !isVec(text_middle_point) || !isName(style)) return null
  const common = { type: 'dimension', from, to, text_middle_point, style } as const
  if (mode === 'linear') return isOneOf(axis, ['x', 'y']) && isVec(dim_line_point) ? { ...common, mode, axis, dim_line_point } : null
  if (mode === 'aligned') return isVec(dim_line_point) ? { ...common, mode, dim_line_point } : null
  if (mode === 'radius' || mode === 'diameter') return isNumber(offset) && offset >= 0 ? { ...common, mode, offset } : null
  return mode === 'angular' && isVec(vertex) && isSize(offset) ? { ...common, mode, vertex, offset } : null
}

function parseHatch({ points, bulges, holes, hole_bulges, pattern, pattern_scale, pattern_angle }: Raw): Shape | null {
  if (!isRing(points, bulges) || !Array.isArray(holes) || !Array.isArray(hole_bulges)) return null
  if (holes.length > MAX_FILL_HOLES || hole_bulges.length !== holes.length || !holes.every((hole, i) => isRing(hole, hole_bulges[i]))) return null
  if (holes.reduce((sum: number, hole: Vec[]) => sum + hole.length, points.length) > MAX_FILL_POINTS || !isOneOf(pattern, HATCH_PATTERNS)) return null
  const shape = { type: 'hatch', points, bulges: bulges as number[], holes, hole_bulges, pattern } as const
  // The CLI looks for a pattern named SOLID when a solid fill has a scale.
  if (pattern === 'SOLID') return shape
  return isSize(pattern_scale) && isNumber(pattern_angle) ? { ...shape, pattern_scale, pattern_angle } : null
}

/** Copies only the known fields, so nothing else reaches the CLI. */
export function parseShape(raw: unknown): Shape | null {
  if (!isRaw(raw)) return null
  const { type, from, to, points, bulges, closed, center, radius, start_deg, end_deg, at, value, height, rotation_deg, justify, major_axis, ratio, style, width } = raw
  switch (type) {
    case 'line':
      return isVec(from) && isVec(to) ? { type, from, to } : null
    case 'polyline':
      return isRing(points, bulges) ? { type, points, bulges: bulges as number[], closed: closed === true } : null
    case 'circle':
      return isVec(center) && isSize(radius) ? { type, center, radius } : null
    case 'arc':
      return isVec(center) && isSize(radius) && isNumber(start_deg) && isNumber(end_deg) ? { type, center, radius, start_deg, end_deg } : null
    case 'ellipse':
      return isVec(center) && isVec(major_axis) && isSize(ratio) && ratio <= 1 ? { type, center, major_axis, ratio } : null
    case 'text': {
      if (!isVec(at) || !isSize(height) || !isNumber(rotation_deg) || !isLine(value) || value === '') return null
      if (justify !== undefined && !isOneOf(justify, JUSTIFIES)) return null
      return { type, at, value, height, rotation_deg, ...(justify ? { justify } : {}) }
    }
    case 'mtext':
      return isVec(at) && isLongText(value) && isSize(height) && isNumber(width) && width >= 0 ? { type, at, value, height, width } : null
    case 'leader':
      return isList(points, isVec) && points.length > 1 && points.length <= MAX_LEADER_POINTS && isName(style) ? { type, points, style } : null
    case 'dimension':
      return parseDimension(raw)
    case 'hatch':
      return parseHatch(raw)
    default:
      return null
  }
}
