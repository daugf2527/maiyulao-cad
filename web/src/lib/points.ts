import type { Point } from '../../shared/types.ts'

export const distance = (a: Point, b: Point) => Math.hypot(b.x - a.x, b.y - a.y)

/** The angle from a to b as AutoCAD shows it: 0 to the right, counted against the clock, in degrees. */
export function angle(a: Point, b: Point): number {
  const degrees = (Math.atan2(b.y - a.y, b.x - a.x) * 180) / Math.PI
  return degrees < 0 ? degrees + 360 : degrees
}

/** The same direction as an angle between half a turn left and half a turn right, in radians. */
export const turnOf = (radians: number) => Math.atan2(Math.sin(radians), Math.cos(radians))

/** Ortho: keeps the point straight across or straight up from `from`, whichever is closer. */
export const straighten = (from: Point, to: Point): Point =>
  Math.abs(to.x - from.x) >= Math.abs(to.y - from.y) ? { x: to.x, y: from.y } : { x: from.x, y: to.y }

const NUMBER = String.raw`[+-]?(?:\d+\.?\d*|\.\d+)`
const DISTANCE = new RegExp(`^${NUMBER}$`)
/** True for `500`: how far, but not where to. */
export const isDistance = (text: string) => DISTANCE.test(text)
const PAIR = new RegExp(`^([@#]?)(${NUMBER})([,<])(${NUMBER})$`)

/**
 * Reads what AutoCAD lets you type for a point: `500` goes that far toward the pointer, `100,50` and `100<45`
 * count from the last point, and `#100,50` is an exact place. Without a last point, `100,50` is an exact place too.
 */
export function readPoint(text: string, from: Point | null, toward: Point | null): Point | null {
  if (DISTANCE.test(text)) {
    if (!from || !toward) return null
    const length = distance(from, toward)
    if (length === 0) return null
    const share = Number(text) / length
    return { x: from.x + (toward.x - from.x) * share, y: from.y + (toward.y - from.y) * share }
  }
  const match = PAIR.exec(text)
  if (!match) return null
  const [first, second] = [Number(match[2]), Number(match[4])]
  const turn = (second * Math.PI) / 180
  const offset = match[3] === ',' ? { x: first, y: second } : { x: first * Math.cos(turn), y: first * Math.sin(turn) }
  if (match[1] === '@' && !from) return null
  const start = match[1] === '#' || !from ? { x: 0, y: 0 } : from
  return { x: start.x + offset.x, y: start.y + offset.y }
}
