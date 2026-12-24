import type { Vec } from './types.ts'

/** The circle through three points. It is worked out next to `p`, because CAD coordinates can be very large. */
export function circleThrough(p: Vec, q: Vec, r: Vec): { center: Vec; radius: number } | null {
  const [ax, ay] = [q[0] - p[0], q[1] - p[1]]
  const [bx, by] = [r[0] - p[0], r[1] - p[1]]
  const d = 2 * (ax * by - ay * bx)
  if (d === 0) return null
  const aa = ax * ax + ay * ay
  const bb = bx * bx + by * by
  const x = (by * aa - ay * bb) / d
  const y = (ax * bb - bx * aa) / d
  return { center: [p[0] + x, p[1] + y], radius: Math.hypot(x, y) }
}
