import type { ChangeAction, Point, Vec } from './types.ts'

/** Moves a point: x' = a x + c y + e, and y' = b x + d y + f. The same order as in CSS and SVG. */
export type Matrix = [a: number, b: number, c: number, d: number, e: number, f: number]

const RADIANS = Math.PI / 180

/** The same change, but with `center` as the point that stays where it is. */
const about = ([x, y]: Vec, a: number, b: number, c: number, d: number): Matrix => [a, b, c, d, x - a * x - c * y, y - b * x - d * y]

export const shift = ([x, y]: Vec): Matrix => [1, 0, 0, 1, x, y]
export const grow = (center: Vec, factor: number) => about(center, factor, 0, 0, factor)
export function turn(center: Vec, degrees: number): Matrix {
  const [cos, sin] = [Math.cos(degrees * RADIANS), Math.sin(degrees * RADIANS)]
  return about(center, cos, sin, -sin, cos)
}
export function flip([p, q]: [Vec, Vec]): Matrix {
  const double = 2 * Math.atan2(q[1] - p[1], q[0] - p[0])
  const [cos, sin] = [Math.cos(double), Math.sin(double)]
  return about(p, cos, sin, sin, -cos)
}

export const apply = ([a, b, c, d, e, f]: Matrix, [x, y]: Vec): Vec => [a * x + c * y + e, b * x + d * y + f]
export const applyTo = (matrix: Matrix, { x, y }: Point): Point => {
  const [left, up] = apply(matrix, [x, y])
  return { x: left, y: up }
}

/** The change that puts everything back. Only for changes that keep some size, which all of the ones above do. */
export function invert([a, b, c, d, e, f]: Matrix): Matrix {
  const size = a * d - b * c
  const [p, q, r, s] = [d / size, -b / size, -c / size, a / size]
  return [p, q, r, s, -(p * e + r * f), -(q * e + s * f)]
}

/** Where the chosen objects end up. Empty when a change does more than put them somewhere. */
export function placesOf(action: ChangeAction): Matrix[] {
  switch (action.op) {
    case 'move':
    case 'copy':
      return [shift(action.delta)]
    case 'rotate':
      return [turn(action.center, action.angle_deg)]
    case 'scale':
      return [grow(action.center, action.factor)]
    case 'mirror':
      return [flip(action.axis)]
    case 'array':
      return Array.from({ length: action.rows * action.cols - 1 }, (_, i) =>
        shift([((i + 1) % action.cols) * action.spacing[0], Math.floor((i + 1) / action.cols) * action.spacing[1]]),
      )
    case 'polar':
      return Array.from({ length: action.items - 1 }, (_, i) => turn(action.center, (i + 1) * action.step_deg))
    default:
      return []
  }
}

/** True when the originals are not in their old place afterwards. */
export function leaves(action: ChangeAction): boolean {
  switch (action.op) {
    case 'copy':
    case 'array':
    case 'polar':
    case 'offset':
    case 'set':
    case 'draw_order':
      return false
    case 'mirror':
      return !action.keep_source
    case 'rotate':
    case 'scale':
      return action.copy_at === undefined
    default:
      return true
  }
}
