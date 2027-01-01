/** Straight sizes. The page makes them from clicks, and the helper from the steps of the AI. */
import type { Dimension, DimStyle, Point, Vec } from './types.ts'

/** Allowance for rounding only. It is a share of a line's length or an angle in radians, never drawing units. */
export const ROUNDING = 1e-9
export const toPoint = ([x, y]: Vec): Point => ({ x, y })
export const toVec = ({ x, y }: Point): Vec => [x, y]
export const distance = (a: Point, b: Point) => Math.hypot(b.x - a.x, b.y - a.y)

export const plus = ({ x, y }: Point, [dx, dy]: Vec, by: number): Point => ({ x: x + dx * by, y: y + dy * by })
export const across = (a: Point, b: Point): Vec => {
  const length = distance(a, b)
  return [(b.x - a.x) / length, (b.y - a.y) / length]
}
export const dot = (a: Point, b: Point, [x, y]: Vec) => (b.x - a.x) * x + (b.y - a.y) * y
/** The side that is up for someone who reads along this direction, from below or from the right. */
export const above = ([x, y]: Vec): Vec => (x > ROUNDING || (Math.abs(x) <= ROUNDING && y > 0) ? [-y, x] : [y, -x])

/** About how wide a digit is, as a share of its height. */
export const DIGIT = 0.8
export const shownNumber = (value: number, { decimals, comma }: DimStyle) => `${Number(value.toFixed(decimals))}`.replace('.', comma ? ',' : '.')
const widthOf = (size: number, style: DimStyle) => shownNumber(size, style).length * style.height * DIGIT

/**
 * Where the middle of the text goes: above the line, with half its height between them. The page works this out,
 * because the CLI (`dimension` in dimensions.rs) leaves the scale of the style out, and the text then covers the line.
 * `gap` is how far the line is above what it measures, so below 0 the text comes between the two.
 */
function textAt(middle: Point, along: Vec, size: number, gap: number, style: DimStyle): Vec {
  const { height, isLevel } = style
  const up = above(along)
  if (!isLevel) return toVec(plus(middle, up, height))
  // Beside a steep line, level text needs its width. When there is no room for it before the object, it goes to the other side.
  const room = (Math.abs(up[0]) * widthOf(size, style) + (Math.abs(up[1]) + 1) * height) / 2
  const isInside = gap * room < 0
  return toVec(plus(middle, up, isInside && Math.abs(gap) < room * 2 ? -room : room))
}

/** The two ends of the dimension line of a straight size. */
export function lineEnds(from: Point, to: Point, at: Point, along: Vec): [Point, Point] {
  const up: Vec = [-along[1], along[0]]
  return [plus(from, up, dot(from, at, up)), plus(to, up, dot(to, at, up))]
}
export const ALONG: Record<'x' | 'y', Vec> = { x: [1, 0], y: [0, 1] }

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
    text_middle_point: textAt({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 }, along, distance(a, b), dot(from, at, above(along)), style),
  } as const
  return axis ? { ...common, mode: 'linear', axis } : { ...common, mode: 'aligned' }
}
