import { boxAround, boxOfAll } from '../../../../shared/box.ts'
import type { Box, Edge, Point, Shape } from '../../../../shared/types.ts'
import { isArc, lengthOf, partOf, pointAt, toPoint } from '../../../lib/edges.ts'
import type { LiveStep } from '../../../lib/types.ts'
import { edgesOf, RADIANS } from '../../../lib/shapes.ts'
import { placeOf } from '../points/textSize.ts'
import { LINE_SPACING } from '../../../lib/textSpacing.ts'

/** How long the drawing of one step takes at most. */
const STEP_MS = 240
/** A script gives all its objects at once. However many wait, they are drawn in about this time, so the person sees them come. */
const ALL_MS = 3600
/** The part of that time in which the pen goes to where the step begins. */
const WAY = 0.3
/** With more edges than this, only the end result is worth a picture. */
const MANY = 400

export type Trace = { edges: Edge[]; lengths: number[]; total: number; start: Point; end: Point }

export function traceOf(shape: Shape): Trace {
  const all = edgesOf(shape)
  const edges = all.length > MANY ? [] : all
  const lengths = edges.map(lengthOf)
  const at = toPoint(shape.type === 'text' || shape.type === 'mtext' ? shape.at : shape.type === 'hatch' ? shape.points[0]! : [0, 0])
  const [first, last] = [all[0], all.at(-1)]
  return { edges, lengths, total: lengths.reduce((sum, length) => sum + length, 0), start: first ? pointAt(first, 0) : at, end: last ? pointAt(last, 1) : at }
}

/** Where the pen is after a share of the time for a step, and what it has drawn by then. */
export function penAt({ edges, lengths, total, start, end }: Trace, from: Point, share: number): { tip: Point; drawn: Edge[] } {
  if (share < WAY || edges.length === 0) {
    const way = Math.min(1, share / WAY)
    const part = way * way * (3 - 2 * way)
    return { tip: { x: from.x + (start.x - from.x) * part, y: from.y + (start.y - from.y) * part }, drawn: [] }
  }
  let left = ((share - WAY) / (1 - WAY)) * total
  for (const [i, edge] of edges.entries()) {
    const length = lengths[i]!
    if (left < length) return { tip: pointAt(edge, left / length), drawn: [...edges.slice(0, i), partOf(edge, 0, left / length)] }
    left -= length
  }
  return { tip: end, drawn: edges }
}

/** How many steps are drawn, and how far the next one is. `time` is for each step. */
export type Progress = { count: number; share: number; time: number }
/** How long a step takes when this many wait. It stays the same until new ones come, so all of them are there in time. */
export const stepTime = (waiting: number) => Math.min(STEP_MS, ALL_MS / Math.max(1, waiting))
export function forward({ count, share, time }: Progress, ms: number, total: number): Progress {
  const done = share + ms / time
  const next = count + Math.floor(done)
  return next >= total ? { count: total, share: 0, time } : { count: next, share: done % 1, time }
}

/** About how wide a letter is, as a share of its height. A Chinese one is as wide as it is high. */
const LETTER = 0.8
const widthOf = (words: string, height: number) => [...words].reduce((sum, letter) => sum + (letter > '\u2e80' ? 1 : LETTER), 0) * height
function cornersOf({ at, value, height, rotation_deg, justify }: Extract<Shape, { type: 'text' }>): Point[] {
  const { across, down } = placeOf(justify)
  const width = widthOf(value, height)
  const [cos, sin] = [Math.cos(rotation_deg * RADIANS), Math.sin(rotation_deg * RADIANS)]
  return [[0, 0], [1, 0], [0, 1], [1, 1]].map(([right, up]) => {
    const [x, y] = [(right! - across) * width, (up! - down) * height]
    return { x: at[0] + x * cos - y * sin, y: at[1] + x * sin + y * cos }
  })
}

/** A long text hangs below its point. With no width, its longest line says how wide it is. */
function cornersOfLong({ at: [x, y], value, height, width }: Extract<Shape, { type: 'mtext' }>): Point[] {
  const lines = value.split('\n')
  const wide = width || Math.max(...lines.map((line) => widthOf(line, height)))
  const rows = width ? lines.reduce((sum, line) => sum + Math.max(1, Math.ceil(widthOf(line, height) / width)), 0) : lines.length
  return [{ x, y }, { x: x + wide, y: y - rows * height * LINE_SPACING }]
}

/** Only the part of an arc that is there, because the swing of a door is a quarter of its circle. */
const PLACES = [0, 0.25, 0.5, 0.75, 1]
const known = new WeakMap<Shape, Box>()
export function boxOfShape(shape: Shape): Box {
  const before = known.get(shape)
  if (before) return before
  const boxes = edgesOf(shape).flatMap((edge) => (isArc(edge) ? PLACES : [0, 1]).map((share) => boxAround(pointAt(edge, share), 0)))
  if (shape.type === 'hatch') boxes.push(...shape.points.map((point) => boxAround(toPoint(point), 0)))
  if (shape.type === 'text') boxes.push(...cornersOf(shape).map((point) => boxAround(point, 0)))
  if (shape.type === 'mtext') boxes.push(...cornersOfLong(shape).map((point) => boxAround(point, 0)))
  const box = boxOfAll(boxes)
  known.set(shape, box)
  return box
}
/** Around everything that will be in the drawing, so without what the CLI refused. */
export function boxOfSteps(steps: LiveStep[]): Box | null {
  const boxes = steps.filter(({ isRefused }) => !isRefused).flatMap(({ shape, newStyle }) =>
    shape.type === 'dimension' && newStyle ? [boxOfShape(shape), boxAround(toPoint(shape.text_middle_point), newStyle.height)] : [boxOfShape(shape)])
  return boxes.length > 0 ? boxOfAll(boxes) : null
}
