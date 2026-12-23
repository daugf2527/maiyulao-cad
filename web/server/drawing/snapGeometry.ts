import type { SnapGeometry, Vec } from '../../shared/types.ts'

export type CliEntity = { etype: string; layer: string; points: Vec[]; closed: boolean }
type Arc = Omit<SnapGeometry['arcs'][number], 'layer'>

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

/** The circle through three points. It is worked out next to `p`, because CAD coordinates can be very large. */
function circleThrough(p: Vec, q: Vec, r: Vec): { center: Vec; radius: number } | null {
  const [ax, ay] = minus(q, p)
  const [bx, by] = minus(r, p)
  const d = 2 * (ax * by - ay * bx)
  if (d === 0) return null
  const aa = ax * ax + ay * ay
  const bb = bx * bx + by * by
  const x = (by * aa - ay * bb) / d
  const y = (ax * bb - bx * aa) / d
  return { center: [p[0] + x, p[1] + y], radius: Math.hypot(x, y) }
}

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

export function snapGeometry(entities: CliEntity[]): SnapGeometry {
  const layerIndex = new Map<string, number>()
  const result: SnapGeometry = { layers: [], lines: [], arcs: [], ends: [] }

  const addPolyline = (points: Vec[], layer: number) => {
    let i = 0
    while (i + 1 < points.length) {
      const end = arcEnd(points, i)
      const arc = end > i ? fitArc(points.slice(i, end + 1)) : null
      if (arc) result.arcs.push({ ...arc, layer })
      else result.lines.push({ a: points[i]!, b: points[i + 1]!, layer })
      i = arc ? end : i + 1
    }
  }

  for (const { etype, layer: name, points, closed } of entities) {
    if (points.length < 2) continue
    if (!layerIndex.has(name)) layerIndex.set(name, result.layers.push(name) - 1)
    const layer = layerIndex.get(name)!
    if (etype === 'LINE' || etype === 'LWPOLYLINE' || etype === 'POLYLINE') {
      addPolyline(closed ? [...points, points[0]!] : points, layer)
    } else if (etype === 'ARC' || etype === 'CIRCLE') {
      const arc = fitArc(points, etype === 'CIRCLE')
      if (arc) result.arcs.push({ ...arc, layer })
    } else if ((etype === 'SPLINE' || etype === 'ELLIPSE') && !closed) {
      result.ends.push({ at: points[0]!, layer }, { at: points.at(-1)!, layer })
    }
  }
  return result
}
