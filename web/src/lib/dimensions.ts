import type { Dimension, DimStyle, Edge, Point, Vec } from '../../shared/types.ts'
import { heading, isArc, meetings, onArc, pointAt, ROUNDING, toPoint, toVec } from './edges.ts'
import { distance, turnOf } from './points.ts'

const plus = ({ x, y }: Point, [dx, dy]: Vec, by: number): Point => ({ x: x + dx * by, y: y + dy * by })
const across = (a: Point, b: Point): Vec => {
  const length = distance(a, b)
  return [(b.x - a.x) / length, (b.y - a.y) / length]
}
const dot = (a: Point, b: Point, [x, y]: Vec) => (b.x - a.x) * x + (b.y - a.y) * y
/** The side that is up for someone who reads along this direction, from below or from the right. */
const above = ([x, y]: Vec): Vec => (x > ROUNDING || (Math.abs(x) <= ROUNDING && y > 0) ? [-y, x] : [y, -x])

/** About how wide a digit is, as a share of its height. */
const DIGIT = 0.8

/**
 * Where the middle of the text goes: above the line, with half its height between them. The page works this out,
 * because the CLI (`dimension` in dimensions.rs) leaves the scale of the style out, and the text then covers the line.
 */
const textAt = (middle: Point, along: Vec, { height }: DimStyle): Vec => toVec(plus(middle, above(along), height))

/** The two ends of the dimension line of a straight size. */
function lineEnds(from: Point, to: Point, at: Point, along: Vec): [Point, Point] {
  const up: Vec = [-along[1], along[0]]
  return [plus(from, up, dot(from, at, up)), plus(to, up, dot(to, at, up))]
}
const ALONG: Record<'x' | 'y', Vec> = { x: [1, 0], y: [0, 1] }

/** Straight across or straight up: whichever the pointer is further outside of. */
export function axisFor(from: Point, to: Point, at: Point): 'x' | 'y' {
  const outside = (a: number, b: number, p: number) => Math.max(Math.min(a, b) - p, p - Math.max(a, b))
  return outside(from.y, to.y, at.y) >= outside(from.x, to.x, at.x) ? 'x' : 'y'
}

/** The size between two points. Without an axis it is their real distance. Null when there is nothing to measure or no room for the line. */
export function straightSize(from: Point, to: Point, at: Point, axis: 'x' | 'y' | null, style: DimStyle): Dimension | null {
  const length = distance(from, to)
  if (length === 0) return null
  const along = axis ? ALONG[axis] : across(from, to)
  const [a, b] = lineEnds(from, to, at, along)
  const close = length * ROUNDING
  if (distance(a, b) <= close || (distance(a, from) <= close && distance(b, to) <= close)) return null
  const common = {
    type: 'dimension', from: toVec(from), to: toVec(to), dim_line_point: toVec(b), style: style.name,
    text_middle_point: textAt({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 }, along, style),
  } as const
  return axis ? { ...common, mode: 'linear', axis } : { ...common, mode: 'aligned' }
}

const shownNumber = (value: number, { decimals, comma }: DimStyle) => `${Number(value.toFixed(decimals))}`.replace('.', comma ? ',' : '.')

/** The size of a circle or an arc, with its line toward the pointer and the text at its end, or inside when the pointer is there. */
export function roundSize(mode: 'radius' | 'diameter', { center, radius }: { center: Vec; radius: number }, at: Point, style: DimStyle): Dimension | null {
  const middle = toPoint(center)
  const away = distance(middle, at)
  if (away === 0) return null
  const out = across(middle, at)
  const offset = Math.max(0, away - radius)
  // This text does not turn with the line, so a wide one needs more room above a steep line.
  const width = (shownNumber(mode === 'radius' ? radius : radius * 2, style).length + 1) * style.height * DIGIT
  const [side, rise] = above(out)
  const room = (Math.abs(side) * width) / 2 + Math.abs(rise) * style.height
  const text = plus(plus(middle, out, offset > 0 ? away : radius / 2), [side, rise], room)
  return { type: 'dimension', mode, from: center, to: toVec(plus(middle, out, radius)), offset, text_middle_point: toVec(text), style: style.name }
}

/** The angle between two lines, on the side where the pointer is. Null when they never meet. */
export function angleSize(one: Edge, two: Edge, at: Point, style: DimStyle): Dimension | null {
  const [vertex] = isArc(one) || isArc(two) ? [] : meetings(one, two)
  if (!vertex) return null
  const radius = distance(vertex, at)
  if (radius === 0) return null
  const [u, v] = [heading(one, 0), heading(two, 0)]
  // The pointer is a sum of the two directions. Their signs tell on which side of each line it is.
  const cross = u[0] * v[1] - u[1] * v[0]
  const [x, y] = [at.x - vertex.x, at.y - vertex.y]
  const [along, beside] = [(x * v[1] - y * v[0]) / cross, (u[0] * y - u[1] * x) / cross]
  const side = (edge: Edge, way: Vec, sign: number): Point => {
    const direction: Vec = [way[0] * sign, way[1] * sign]
    // The far end of the line itself, so the CLI only adds a line where the arc is further out.
    const ends = [pointAt(edge, 0), pointAt(edge, 1)].sort((p, q) => dot(vertex, q, direction) - dot(vertex, p, direction))
    return dot(vertex, ends[0]!, direction) > radius * ROUNDING ? ends[0]! : plus(vertex, direction, radius)
  }
  const [a, b] = [side(one, u, along < 0 ? -1 : 1), side(two, v, beside < 0 ? -1 : 1)]
  const [p, q] = [across(vertex, a), across(vertex, b)]
  const middle = across({ x: 0, y: 0 }, { x: p[0] + q[0], y: p[1] + q[1] })
  return {
    type: 'dimension', mode: 'angular', vertex: toVec(vertex), from: toVec(a), to: toVec(b), offset: radius, style: style.name,
    text_middle_point: toVec(plus(vertex, middle, radius + style.height * 1.5)),
  }
}

/** The lines of a size, without the arrows and the text. */
export function dimensionEdges(size: Dimension): Edge[] {
  const [from, to] = [toPoint(size.from), toPoint(size.to)]
  if (size.mode === 'angular') {
    const vertex = toPoint(size.vertex)
    const start = Math.atan2(from.y - vertex.y, from.x - vertex.x)
    const sweep = turnOf(Math.atan2(to.y - vertex.y, to.x - vertex.x) - start)
    const arc = { center: size.vertex, radius: size.offset, start, sweep }
    return [arc, { a: size.from, b: toVec(onArc(arc, start)) }, { a: size.to, b: toVec(onArc(arc, start + sweep)) }]
  }
  if ('offset' in size) {
    const out = across(from, to)
    const start = size.mode === 'radius' ? from : plus(from, out, -distance(from, to))
    return [{ a: toVec(start), b: toVec(plus(to, out, size.offset)) }]
  }
  const [a, b] = lineEnds(from, to, toPoint(size.dim_line_point), size.mode === 'linear' ? ALONG[size.axis] : across(from, to))
  return [{ a: size.from, b: toVec(a) }, { a: toVec(a), b: toVec(b) }, { a: toVec(b), b: size.to }]
}

/** What the text of a size says, and how far it is turned, in degrees. */
export function dimensionText(size: Dimension, style: DimStyle): { value: string; turn: number } {
  const [from, to] = [toPoint(size.from), toPoint(size.to)]
  const length = distance(from, to)
  switch (size.mode) {
    case 'radius':
      return { value: `R${shownNumber(length, style)}`, turn: 0 }
    case 'diameter':
      return { value: `Ø${shownNumber(length * 2, style)}`, turn: 0 }
    case 'angular': {
      const [arc] = dimensionEdges(size)
      return { value: `${isArc(arc!) ? Math.round((Math.abs(arc.sweep) * 180) / Math.PI) : 0}°`, turn: 0 }
    }
    case 'linear':
      return { value: shownNumber(size.axis === 'x' ? Math.abs(to.x - from.x) : Math.abs(to.y - from.y), style), turn: size.axis === 'x' ? 0 : 90 }
    case 'aligned': {
      const [x, y] = above(across(from, to))
      return { value: shownNumber(length, style), turn: turnOf(Math.atan2(y, x) - Math.PI / 2) * (180 / Math.PI) }
    }
  }
}
