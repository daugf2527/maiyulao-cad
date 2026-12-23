import { circleThrough } from '../../shared/circle.ts'
import type { Arc, Edge, Entity, Part, SnapGeometry, Vec } from '../../shared/types.ts'

/**
 * The CLI sends curves as short straight steps. Snapping to those would invent
 * corners that are not in the drawing, so the real arcs are worked out again.
 * `ArcStepPolicy::SceneDeterministic` in policy.rs never turns more than PI / 32
 * per step and never uses fewer than 4 steps, which tells an arc from a corner.
 */
const MAX_STEP = (Math.PI / 32) * (1 + 1e-6)
const MIN_STEPS = 4
/** How far steps may differ from each other, and points from the circle, before it is not an arc. */
const SAME_STEP = 1e-4
const ON_CIRCLE = 1e-6

const minus = (p: Vec, q: Vec): Vec => [p[0] - q[0], p[1] - q[1]]
const turn = (u: Vec, v: Vec) => Math.atan2(u[0] * v[1] - u[1] * v[0], u[0] * v[0] + u[1] * v[1])
const near = (a: number, b: number) => Math.abs(a - b) <= SAME_STEP * Math.abs(a)

/** Turns steps back into the arc they came from, or null when they do not lie on one circle. */
export function fitArc(points: Vec[], full = false): Arc | null {
  const at = (part: number) => points[Math.round((points.length - 1) * part)]!
  const circle = full ? circleThrough(at(0), at(1 / 3), at(2 / 3)) : circleThrough(at(0), at(1 / 2), at(1))
  if (!circle || !Number.isFinite(circle.radius)) return null
  const spokes = points.map((p) => minus(p, circle.center))
  if (spokes.some((s) => Math.abs(Math.hypot(...s) - circle.radius) > ON_CIRCLE * circle.radius)) return null
  const swept = spokes.slice(1).reduce((sum, spoke, i) => sum + turn(spokes[i]!, spoke), 0)
  const start = Math.atan2(spokes[0]![1], spokes[0]![0])
  return { ...circle, start, sweep: full ? 2 * Math.PI : swept }
}

/** The last point of the arc that begins at `from`, or `from` itself when none begins there. */
function arcEnd(points: Vec[], from: number): number {
  const step = (i: number) => minus(points[i + 1]!, points[i]!)
  let end = from + 1
  let bend: number | null = null
  while (end + 1 < points.length) {
    const [last, next] = [step(end - 1), step(end)]
    const angle = turn(last, next)
    const steady = near(Math.hypot(...last), Math.hypot(...next)) && (bend === null || near(bend, angle))
    if (angle === 0 || Math.abs(angle) > MAX_STEP || !steady) break
    bend = angle
    end += 1
  }
  return end - from >= MIN_STEPS ? end : from
}

function edgesOf(points: Vec[]): Edge[] {
  const edges: Edge[] = []
  let i = 0
  while (i + 1 < points.length) {
    const end = arcEnd(points, i)
    const arc = end > i ? fitArc(points.slice(i, end + 1)) : null
    edges.push(arc ?? { a: points[i]!, b: points[i + 1]! })
    i = arc ? end : i + 1
  }
  return edges
}

/** Gives every different name the next free number. */
function numbering<T>(list: T[]) {
  const known = new Map<string, number>()
  return (name: string, item: T) => {
    const number = known.get(name) ?? list.push(item) - 1
    known.set(name, number)
    return number
  }
}

type Piece = Omit<Part, 'bbox'> & Pick<Entity, 'handle_hex'> & { insert_handle_path?: string[] }

export function snapGeometry(pieces: Piece[]): SnapGeometry {
  const result: SnapGeometry = { layers: [], objects: [], edges: [], ends: [] }
  const layerOf = numbering(result.layers)
  const ownerOf = numbering(result.objects)

  for (const { etype, layer: name, points, closed, handle_hex, insert_handle_path: path } of pieces) {
    if (points.length < 2) continue
    const top = path?.[0]
    const place = () => ({
      layer: layerOf(name, name),
      owner: top ? ownerOf(top, { handle_hex: top, etype: 'INSERT', closed: false }) : ownerOf(handle_hex, { handle_hex, etype, closed }),
    })
    if (etype === 'LINE' || etype === 'LWPOLYLINE' || etype === 'POLYLINE') {
      const at = place()
      for (const edge of edgesOf(closed ? [...points, points[0]!] : points)) result.edges.push({ ...edge, ...at })
    } else if (etype === 'ARC' || etype === 'CIRCLE') {
      const arc = fitArc(points, etype === 'CIRCLE')
      if (arc) result.edges.push({ ...arc, ...place() })
    } else if ((etype === 'SPLINE' || etype === 'ELLIPSE') && !closed) {
      const at = place()
      result.ends.push({ at: points[0]!, ...at }, { at: points.at(-1)!, ...at })
    }
  }
  return result
}
