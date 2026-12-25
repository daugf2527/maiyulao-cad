import { circleThrough } from '../../../shared/circle.ts'
import { apply, turn } from '../../../shared/matrix.ts'
import { JUSTIFIES, type Justify, type Point, type Shape, type Vec } from '../../../shared/types.ts'
import { angle, distance, turnOf } from '../../lib/points.ts'
import { RADIANS } from '../../lib/shapes.ts'
import { LINE_SPACING } from '../../lib/textSpacing.ts'
import type { DrawTool } from '../../lib/types.ts'
import type { Option } from './options.ts'

export type DraftOption = Extract<Option, 'close' | 'undo' | 'arc' | 'line' | 'diameter' | 'twoPoint' | 'threePoint' | 'center' | 'justify' | Justify>
/** `startCenter` is an arc whose centre came after its start, so its points are in another order. */
type Way = Exclude<DraftOption, 'close' | 'undo' | 'line' | 'justify' | Justify> | 'startCenter'
export type DraftPrompt =
  | 'first' | 'next' | 'second' | 'third' | 'corner' | 'otherCorner' | 'center' | 'radius' | 'diameter'
  | 'arcStart' | 'arcSecond' | 'arcEnd' | 'arcEndOrAngle' | 'textAt' | 'textJustify' | 'textPoint' | 'textHeight' | 'textAngle' | 'textLine'

/** An object that is being drawn: the answers so far. Each function below returns a new one, or null for an answer that does not fit. */
export type Draft = {
  tool: DrawTool
  points: Point[]
  /** The option in use, such as Arc in PLINE or 3P in CIRCLE. */
  way: Way | null
  /** PLINE: how the part after each point bends. */
  bulges: number[]
  closed: boolean
  /** TEXT. `choosing` is true while the person picks how it is justified. */
  justify: Justify
  choosing: boolean
  height: number | null
  rotation: number | null
  lines: string[]
}

/** The sizes that were used last. The next drawing offers them again, as AutoCAD does. */
export type Sizes = { height: number | null; radius: number | null }

export const startDraft = (tool: DrawTool): Draft => ({
  tool, points: [], way: null, bulges: [], closed: false, justify: 'L', choosing: false, height: null, rotation: null, lines: [],
})

const vec = ({ x, y }: Point): Vec => [x, y]
const same = (a: Point, b: Point) => a.x === b.x && a.y === b.y
const direction = (a: Point, b: Point) => Math.atan2(b.y - a.y, b.x - a.x)

/** The bend that leaves the last point in the direction the polyline had there. */
function smoothBulge({ points, bulges }: Draft, to: Point): number | null {
  const [before, at] = [points.at(-2), points.at(-1)!]
  const heading = before ? direction(before, at) + 2 * Math.atan(bulges.at(-1) ?? 0) : 0
  const bulge = Math.tan(turnOf(direction(at, to) - heading) / 2)
  // Straight back would need an endless arc.
  return Math.abs(bulge) < 1e6 ? bulge : null
}

function circleOf({ points, way }: Draft): Shape | null {
  const [a, b, c] = points
  if (!a || !b) return null
  if (way === 'threePoint') {
    const circle = c && circleThrough(vec(a), vec(b), vec(c))
    return circle ? { type: 'circle', ...circle } : null
  }
  const size = distance(a, b)
  if (way === 'twoPoint') return { type: 'circle', center: [(a.x + b.x) / 2, (a.y + b.y) / 2], radius: size / 2 }
  return { type: 'circle', center: vec(a), radius: way === 'diameter' ? size / 2 : size }
}

function arcOf({ points, way }: Draft): Shape | null {
  const [a, b, c] = points
  if (!a || !b || !c) return null
  // The centre comes first or second. The arc then runs against the clock, and the last point only gives its angle.
  if (way === 'center' || way === 'startCenter') {
    const [center, start] = way === 'center' ? [a, b] : [b, a]
    const [from, to] = [angle(center, start), angle(center, c)]
    return from === to ? null : { type: 'arc', center: vec(center), radius: distance(center, start), start_deg: from, end_deg: to }
  }
  const circle = circleThrough(vec(a), vec(b), vec(c))
  if (!circle) return null
  const center = { x: circle.center[0], y: circle.center[1] }
  const left = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x) > 0
  const [from, to] = left ? [a, c] : [c, a]
  return { type: 'arc', ...circle, start_deg: angle(center, from), end_deg: angle(center, to) }
}

/** Where a line of text starts. Every line is a little lower, across the direction of the text. */
export function lineStart({ points, height, rotation }: Draft, line: number): Point {
  const down = line * (height ?? 0) * LINE_SPACING
  const turn = (rotation ?? 0) * RADIANS
  const at = points[0]!
  return { x: at.x + down * Math.sin(turn), y: at.y - down * Math.cos(turn) }
}

/** Everything that is finished enough to keep, also when the command is stopped here. */
export function shapesOf(draft: Draft): Shape[] {
  const { tool, points, bulges, closed, height, rotation, lines, justify } = draft
  const [a, b] = points
  switch (tool) {
    case 'line':
      return points.flatMap((from, i) => {
        const to = points[i + 1] ?? (closed ? a : undefined)
        return to ? [{ type: 'line', from: vec(from), to: vec(to) }] : []
      })
    case 'polyline':
      return b ? [{ type: 'polyline', points: points.map(vec), bulges: points.map((_, i) => bulges[i] ?? 0), closed }] : []
    case 'rectangle':
      return a && b ? [{ type: 'polyline', points: [vec(a), [b.x, a.y], vec(b), [a.x, b.y]], bulges: [0, 0, 0, 0], closed: true }] : []
    case 'circle':
      return [circleOf(draft)].filter((shape) => shape !== null)
    case 'arc':
      return [arcOf(draft)].filter((shape) => shape !== null)
    case 'text':
      return lines.flatMap((value, i) =>
        value.trim() === ''
          ? []
          : [{ type: 'text', at: vec(lineStart(draft, i)), value, height: height!, rotation_deg: rotation!, ...(justify === 'L' ? {} : { justify }) }],
      )
  }
}

/** How many points each tool takes. The others go on until the person stops. */
const pointsFor = ({ tool, way }: Draft) =>
  tool === 'rectangle' ? 2 : tool === 'arc' || way === 'threePoint' ? 3 : tool === 'circle' ? 2 : Infinity

export const isDone = (draft: Draft) => draft.closed || draft.points.length >= pointsFor(draft)

export function addPoint(draft: Draft, at: Point): Draft | null {
  const { tool, points, way, bulges } = draft
  const [first, last] = [points[0], points.at(-1)]
  if (tool === 'text' && first) {
    if (same(first, at)) return null
    return draft.height === null ? { ...draft, height: distance(first, at) } : { ...draft, rotation: angle(first, at) }
  }
  if (last && same(last, at)) return null
  if (tool === 'rectangle' && first && (first.x === at.x || first.y === at.y)) return null
  const next = { ...draft, points: [...points, at] }
  if (tool === 'polyline' && last) {
    const bulge = way === 'arc' ? smoothBulge(draft, at) : 0
    return bulge === null ? null : { ...next, bulges: [...bulges, bulge] }
  }
  // Three points in a row make no circle.
  return isDone(next) && shapesOf(next).length === 0 ? null : next
}

/** The end of an arc around its centre, that many degrees from the start. Less than 0 goes with the clock. */
function addAngle(draft: Draft, degrees: number): Draft | null {
  if (degrees % 360 === 0) return null
  const [one, two] = draft.points as [Point, Point]
  const [center, start] = draft.way === 'center' ? [one, two] : [two, one]
  const [x, y] = apply(turn(vec(center), degrees), vec(start))
  const end = { x, y }
  // An arc always runs against the clock, so this one is drawn from its end.
  return degrees > 0 ? addPoint(draft, end) : addPoint({ ...draft, points: draft.way === 'center' ? [center, end] : [end, center] }, start)
}

/** A typed number that is a size and not a distance toward the pointer. */
export function addNumber(draft: Draft, value: number): Draft | null {
  const { tool, points, way, height, rotation } = draft
  const [first] = points
  if (!first || !Number.isFinite(value)) return null
  if (tool === 'circle' && points.length === 1 && (way === null || way === 'diameter')) {
    return value > 0 ? addPoint(draft, { x: first.x + value, y: first.y }) : null
  }
  if (tool === 'arc' && points.length === 2 && (way === 'center' || way === 'startCenter')) return addAngle(draft, value)
  if (tool !== 'text') return null
  if (height === null) return value > 0 ? { ...draft, height: value } : null
  return rotation === null ? { ...draft, rotation: value } : null
}

/** The number that Enter takes, or null when Enter ends the command instead. */
export function offerFor(draft: Draft, { height, radius }: Sizes): number | null {
  const prompt = promptFor(draft)
  if (prompt === 'textAngle') return 0
  if (prompt === 'textHeight') return height
  if (prompt === 'radius') return radius
  return prompt === 'diameter' && radius !== null ? radius * 2 : null
}

export function optionsOf({ tool, points, way, choosing }: Draft): DraftOption[] {
  const count = points.length
  if (tool === 'line' || tool === 'polyline') {
    if (count === 0) return []
    const close: DraftOption[] = count > 2 || (way === 'arc' && count > 1) ? ['close'] : []
    return [...(tool === 'polyline' ? [way === 'arc' ? 'line' : 'arc'] as const : []), ...close, 'undo']
  }
  if (tool === 'circle') return count === 0 && way === null ? ['threePoint', 'twoPoint'] : count === 1 && way === null ? ['diameter'] : []
  if (tool === 'text') return choosing ? [...JUSTIFIES] : count === 0 ? ['justify'] : []
  return tool === 'arc' && count < 2 && way === null ? ['center'] : []
}

const isJustify = (option: DraftOption): option is Justify => JUSTIFIES.some((one) => one === option)

export function choose(draft: Draft, option: DraftOption): Draft | null {
  if (isJustify(option)) return { ...draft, justify: option, choosing: false }
  const { tool, points, bulges, way } = draft
  switch (option) {
    case 'undo':
      return { ...draft, points: points.slice(0, -1), bulges: bulges.slice(0, Math.max(0, points.length - 2)) }
    case 'close': {
      if (tool === 'line') return { ...draft, closed: true }
      const bulge = way === 'arc' ? smoothBulge(draft, points[0]!) : 0
      return bulge === null ? null : { ...draft, closed: true, bulges: [...bulges, bulge] }
    }
    case 'line':
      return { ...draft, way: null }
    case 'justify':
      return { ...draft, choosing: true }
    case 'center':
      return { ...draft, way: points.length === 0 ? 'center' : 'startCenter' }
    default:
      return { ...draft, way: option }
  }
}

export function promptFor({ tool, points, way, height, rotation, justify, choosing }: Draft): DraftPrompt {
  const count = points.length
  switch (tool) {
    case 'line':
    case 'polyline':
      return count === 0 ? 'first' : 'next'
    case 'rectangle':
      return count === 0 ? 'corner' : 'otherCorner'
    case 'circle':
      if (way === 'twoPoint' || way === 'threePoint') return (['first', 'second', 'third'] as const)[count]!
      return count === 0 ? 'center' : way === 'diameter' ? 'diameter' : 'radius'
    case 'arc':
      if (way === 'center') return (['center', 'arcStart', 'arcEndOrAngle'] as const)[count]!
      return (['arcStart', way === 'startCenter' ? 'center' : 'arcSecond', way === 'startCenter' ? 'arcEndOrAngle' : 'arcEnd'] as const)[count]!
    case 'text':
      if (count === 0) return choosing ? 'textJustify' : justify === 'L' ? 'textAt' : 'textPoint'
      return height === null ? 'textHeight' : rotation === null ? 'textAngle' : 'textLine'
  }
}

/** The point that a distance, an angle and ortho count from. */
export const anchorOf = ({ tool, points, way }: Draft): Point | null =>
  (tool === 'arc' && way === 'center' ? points[0] : points.at(-1)) ?? null
