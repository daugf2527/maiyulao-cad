import { distance, straightSize, toPoint } from '../../../shared/sizes.ts'
import { byName } from '../../../shared/tableName.ts'
import { HATCH_PATTERNS, type DimStyle, type LayerInfo, type Shape, type Vec } from '../../../shared/types.ts'
import type { Json } from '../../cli/run.ts'
import { isList, isOneOf, isRaw, isVec } from '../../editing/checks.ts'
import { parseShape } from '../../editing/shape.ts'
import { readable } from './readable.ts'

/**
 * The most steps for one request. After that the page asks the person if the AI may go on. It is also below the 2,047 objects
 * that one script can give (`__DRAWING_CHUNK_SIZE` in cad_stdlib.js is 2,048, and from there on `toSpec` refuses).
 */
export const MAX_STEPS = 2000

/** One new object of the AI. */
export type DrawStep = { layer: string; shape: Shape; /** The drawing does not have the style of this dimension yet. */ newStyle?: DimStyle }
/** What the steps can use in this drawing. */
export type Known = { layers: LayerInfo[]; dimStyles: DimStyle[]; dimStyle: string; /** Of most text in the drawing. */ textHeight: number; /** The unit of the drawing, when `cad.Drawing` has a word for it. */ unit: string | undefined }

const TYPES = ['line', 'polyline', 'circle', 'arc', 'ellipse', 'text', 'mtext', 'dimension', 'hatch'] as const
/** What each step needs beside its type. */
const NEEDS: Record<(typeof TYPES)[number], string> = {
  line: 'from and to, two different points',
  polyline: 'points, at least two. closed and bulges are optional, with one bulge for each point, and no point twice in a row',
  circle: 'center and a radius above 0',
  arc: 'center, a radius above 0, start_deg and end_deg. A whole turn is a circle',
  ellipse: 'center, a major_axis that is not zero and a ratio above 0 and at most 1',
  text: 'at, a height above 0 and value on one line of at most 255 characters',
  mtext: 'at, a height above 0, a width of 0 or more and value of at most 16384 characters',
  dimension: 'from, to and line_at. With an axis, the two points must be apart along it, and line_at beside them',
  hatch: `points around an area, at least three and none twice in a row, and a pattern: ${HATCH_PATTERNS.join(', ')}. Each hole is an area in the same way`,
}

const isSame = (a: Vec, b: Vec) => a[0] === b[0] && a[1] === b[1]
/** The CLI takes nothing further out (`MAX_SAFE_COORD` in geom2d.rs), and the page could not show it. */
const FARTHEST = 1e15
const isNear = (value: unknown): boolean =>
  typeof value === 'number' ? Math.abs(value) <= FARTHEST : typeof value !== 'object' || value === null || Object.values(value).every(isNear)

/** A ring without its first point again at the end, and its bends. The same ring when it does not come back. */
function opened(points: unknown, bulges: unknown): [unknown, unknown] {
  if (!isList(points, isVec) || points.length < 4 || !isSame(points[0]!, points.at(-1)!)) return [points, bulges]
  return [points.slice(0, -1), Array.isArray(bulges) && bulges.length === points.length ? bulges.slice(0, -1) : bulges]
}
/** Many write the first point again at the end, and the CLI wants `closed` instead. */
function withoutRepeat({ points, bulges, ...rest }: Json): Json {
  const [ring, bends] = opened(points, bulges)
  return ring === points ? { ...rest, points, bulges } : { ...rest, closed: true, points: ring, bulges: bends }
}
/** The CLI refuses the same point twice in a row. The last one is also beside the first when the line is closed. */
const isMoving = (points: Vec[], isClosed: boolean) => points.every((point, i) => (i === 0 ? !isClosed || !isSame(point, points.at(-1)!) : !isSame(point, points[i - 1]!)))
/** Twice the area. Counted from the first point: far from 0, the products of the whole coordinates lose a small area to rounding. */
function areaOf(points: Vec[]) {
  const [ox, oy] = points[0]!
  return points.reduce((sum, [x, y], i) => {
    const [px, py] = points.at(i - 1)!
    return sum + (px - ox) * (y - oy) - (x - ox) * (py - oy)
  }, 0)
}
/** A ring of a fill, around something: the outline, or a hole in it. */
const isArea = (points: Vec[], bulges: number[]) => isMoving(points, true) && (areaOf(points) !== 0 || bulges.some((bulge) => bulge !== 0))

/** The AI may leave out how the lines bend. */
const bends = (points: unknown, bulges: unknown) => bulges ?? (Array.isArray(points) ? points.map(() => 0) : undefined)

/** The same checks as for what the person draws, and first the parts that the AI may leave out. */
function shapeOf(given: Json): Shape | null {
  const raw = given.type === 'polyline' || given.type === 'hatch' ? withoutRepeat(given) : given
  const { type, from, to, points, bulges, holes = [] } = raw
  switch (type) {
    case 'line':
      return isVec(from) && isVec(to) && !isSame(from, to) ? parseShape(raw) : null
    case 'polyline': {
      const shape = parseShape({ ...raw, bulges: bends(points, bulges) })
      return shape?.type === 'polyline' && isMoving(shape.points, shape.closed) ? shape : null
    }
    case 'arc': {
      const shape = parseShape(raw)
      return shape?.type === 'arc' && (shape.end_deg - shape.start_deg) % 360 !== 0 ? shape : null
    }
    case 'text':
      return typeof raw.value === 'string' && raw.value.trim() ? parseShape({ rotation_deg: 0, ...raw }) : null
    case 'mtext':
      return typeof raw.value === 'string' && raw.value.trim() ? parseShape({ width: 0, ...raw }) : null
    case 'ellipse': {
      const shape = parseShape(raw)
      return shape?.type === 'ellipse' && shape.major_axis.some((part) => part !== 0) ? shape : null
    }
    case 'hatch': {
      if (!Array.isArray(points) || points.length < 3 || !Array.isArray(holes)) return null
      // Holes are written like the outline, often with the first point again at the end.
      const given = Array.isArray(raw.hole_bulges) && raw.hole_bulges.length === holes.length ? raw.hole_bulges : undefined
      const rings = holes.map((hole, i) => opened(hole, given?.[i]))
      const inside = rings.map(([hole]) => hole)
      const filled = { ...raw, bulges: bends(points, bulges), holes: inside, hole_bulges: given ? rings.map(([, bent]) => bent) : (raw.hole_bulges ?? inside.map((hole) => bends(hole, undefined))) }
      const shape = parseShape(raw.pattern === 'SOLID' ? filled : { pattern_scale: 1, pattern_angle: 0, ...filled })
      const isFill = shape?.type === 'hatch' && isArea(shape.points, shape.bulges) && shape.holes.every((hole, i) => isArea(hole, shape.hole_bulges[i]!))
      return isFill ? shape : null
    }
    default:
      return parseShape(raw)
  }
}

function dimensionOf({ from, to, axis, line_at: at }: Json, wanted: DimStyle, known: Known): Omit<DrawStep, 'layer'> | null {
  if (!isVec(from) || !isVec(to) || !isVec(at) || (axis !== undefined && !isOneOf(axis, ['x', 'y']))) return null
  const [a, b] = [toPoint(from), toPoint(to)]
  const size = axis === 'x' ? Math.abs(b.x - a.x) : axis === 'y' ? Math.abs(b.y - a.y) : distance(a, b)
  const { style: used, isNew } = readable(wanted, size, known)
  const shape = straightSize(a, b, toPoint(at), axis ?? null, used)
  return shape && { shape, ...(isNew && { newStyle: used }) }
}

/** A step that can be drawn, or in words for the AI why not. */
export function readStep(raw: unknown, known: Known): DrawStep | string {
  if (!isRaw(raw) || !isOneOf(raw.type, TYPES)) return `Each step needs a type: ${TYPES.join(', ')}.`
  if (!isNear(raw)) return `A number is further out than ${FARTHEST}.`
  const { layer = '0', style } = raw
  // The CLI finds layers and styles in any case, so the AI may write them so too.
  const on = byName(known.layers, layer)
  if (!on) return `There is no layer ${JSON.stringify(layer)}. "look" lists them.`
  if (on.hidden) return `The layer ${JSON.stringify(layer)} is hidden, so nobody would see it.`
  const wanted = raw.type === 'dimension' ? byName(known.dimStyles, style ?? known.dimStyle) : undefined
  if (raw.type === 'dimension' && !wanted) {
    return style === undefined
      ? `The dimension style that the drawing uses, ${JSON.stringify(known.dimStyle)}, is not among its styles. Give a style that "look" lists.`
      : `There is no dimension style ${JSON.stringify(style)}. "look" lists them.`
  }
  const plain = raw.type === 'dimension' ? null : shapeOf(raw)
  const found = wanted ? dimensionOf(raw, wanted, known) : plain && { shape: plain }
  return found ? { layer: on.name, ...found } : `A ${raw.type} needs ${NEEDS[raw.type]}.`
}
