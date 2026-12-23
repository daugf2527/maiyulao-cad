import type { Arc, Edge, Shape, SnapGeometry, Vec } from '../../shared/types.ts'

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

/** The straight and round parts of a shape, in order. Text has none. */
export function edgesOf(shape: Shape): Edge[] {
  switch (shape.type) {
    case 'line':
      return [{ a: shape.from, b: shape.to }]
    case 'polyline': {
      const { points, bulges, closed } = shape
      return (closed ? points : points.slice(0, -1)).map((a, i) => {
        const b = points[(i + 1) % points.length]!
        return bulges[i] ? bulgeArc(a, b, bulges[i]) : { a, b }
      })
    }
    case 'circle':
      return [{ center: shape.center, radius: shape.radius, start: 0, sweep: 2 * Math.PI }]
    case 'arc': {
      const turn = (((shape.end_deg - shape.start_deg) % 360) + 360) % 360
      return [{ center: shape.center, radius: shape.radius, start: shape.start_deg * RADIANS, sweep: turn * RADIANS }]
    }
    case 'text':
      return []
  }
}

/** What object snap can find on new shapes, before the CLI has them. */
export function snapOf(groups: { layer: string; shapes: Shape[] }[]): SnapGeometry {
  const objects = groups.flatMap(({ shapes }) => shapes.map(() => ({ handle_hex: '', etype: '', closed: false })))
  const edges = groups.flatMap(({ shapes }, layer) => shapes.map((shape) => ({ layer, edges: edgesOf(shape) })))
    .flatMap((shape, owner) => shape.edges.map((edge) => ({ ...edge, layer: shape.layer, owner })))
  return { layers: groups.map(({ layer }) => layer), objects, edges, ends: [] }
}
