import type { Arc, Edge, Shape, SnapGeometry, Vec } from '../../shared/types.ts'
import { dimensionEdges } from './dimensions.ts'
import { isArc, pointAt, toVec } from './edges.ts'

export const RADIANS = Math.PI / 180

/** The arc from a to b. A bulge is AutoCAD's way to store one: the tangent of a quarter of its angle. */
export function bulgeArc(a: Vec, b: Vec, bulge: number): Arc {
  const [dx, dy] = [b[0] - a[0], b[1] - a[1]]
  /** How far the centre is to the left of the middle of a and b, as a share of their distance. */
  const side = (1 - bulge * bulge) / (4 * bulge)
  const center: Vec = [a[0] + dx / 2 - dy * side, a[1] + dy / 2 + dx * side]
  return {
    center,
    radius: Math.hypot(a[0] - center[0], a[1] - center[1]),
    start: Math.atan2(a[1] - center[1], a[0] - center[0]),
    sweep: 4 * Math.atan(bulge),
  }
}

/**
 * Below this bend, a straight line is closer to the true arc than an arc from its centre, for short and long lines alike. The line is off by
 * `length * bulge / 2`. The centre is `length / (4 * bulge)` away, so its rounding moves the arc by about that times 1e-16.
 * The two are the same near 1e-8.
 */
const STRAIGHT = 1e-8

/** The straight and round parts from one point to the next, and back to the first one when it is closed. */
export const ringOf = (points: Vec[], bulges: number[], closed: boolean): Edge[] =>
  (closed ? points : points.slice(0, -1)).map((a, i) => {
    const b = points[(i + 1) % points.length]!
    const bulge = bulges[i] ?? 0
    return Math.abs(bulge) < STRAIGHT ? { a, b } : bulgeArc(a, b, bulge)
  })

/** The opposite of `ringOf`, for edges that touch end to end and come back to the start. */
export function pointsOf(ring: Edge[]): { points: Vec[]; bulges: number[] } {
  // A bulge has no value for a full turn, and gets inexact close to one.
  const parts = ring.flatMap((edge) =>
    isArc(edge) && Math.abs(edge.sweep) > Math.PI ? [{ ...edge, sweep: edge.sweep / 2 }, { ...edge, start: edge.start + edge.sweep / 2, sweep: edge.sweep / 2 }] : [edge],
  )
  return { points: parts.map((edge) => toVec(pointAt(edge, 0))), bulges: parts.map((edge) => (isArc(edge) ? Math.tan(edge.sweep / 4) : 0)) }
}

/** An ellipse as short straight steps, only for showing one that the CLI does not have yet. */
const STEPS = 72
function ellipseEdges({ center: [x, y], major_axis: [dx, dy], ratio }: Extract<Shape, { type: 'ellipse' }>): Edge[] {
  const at = (i: number): Vec => {
    const [cos, sin] = [Math.cos((i / STEPS) * 2 * Math.PI), Math.sin((i / STEPS) * 2 * Math.PI) * ratio]
    return [x + dx * cos - dy * sin, y + dy * cos + dx * sin]
  }
  return Array.from({ length: STEPS }, (_, i) => ({ a: at(i), b: at((i + 1) % STEPS) }))
}

/** The straight and round parts of a shape, in order. Text has none. */
export function edgesOf(shape: Shape): Edge[] {
  switch (shape.type) {
    case 'line':
      return [{ a: shape.from, b: shape.to }]
    case 'polyline':
      return ringOf(shape.points, shape.bulges, shape.closed)
    case 'circle':
      return [{ center: shape.center, radius: shape.radius, start: 0, sweep: 2 * Math.PI }]
    case 'arc': {
      const turn = (((shape.end_deg - shape.start_deg) % 360) + 360) % 360
      return [{ center: shape.center, radius: shape.radius, start: shape.start_deg * RADIANS, sweep: turn * RADIANS }]
    }
    case 'ellipse':
      return ellipseEdges(shape)
    case 'dimension':
      return dimensionEdges(shape)
    case 'hatch':
      return [ringOf(shape.points, shape.bulges, true), ...shape.holes.map((points, i) => ringOf(points, shape.hole_bulges[i]!, true))].flat()
    case 'leader':
      return ringOf(shape.points, [], false)
    case 'text':
    case 'mtext':
      return []
  }
}

/** The CLI cannot give exact lines for these either, so nothing should snap to them. */
const NO_SNAP = new Set<Shape['type']>(['text', 'mtext', 'ellipse', 'hatch', 'dimension'])

/** What object snap can find on new shapes, before the CLI has them. */
export function snapOf(all: { layer: string; shapes: Shape[] }[]): SnapGeometry {
  const groups = all.map(({ layer, shapes }) => ({ layer, shapes: shapes.filter(({ type }) => !NO_SNAP.has(type)) }))
  const objects = groups.flatMap(({ shapes }) => shapes.map(() => ({ handle_hex: '', etype: '', closed: false })))
  const edges = groups.flatMap(({ shapes }, layer) => shapes.map((shape) => ({ layer, edges: edgesOf(shape) })))
    .flatMap((shape, owner) => shape.edges.map((edge) => ({ ...edge, layer: shape.layer, owner })))
  return { layers: groups.map(({ layer }) => layer), objects, edges, ends: [] }
}
