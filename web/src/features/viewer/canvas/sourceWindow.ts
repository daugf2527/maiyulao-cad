import { applyTo, invert, type Matrix } from '../../../../shared/matrix.ts'
import type { Size, View } from './view.ts'

/** A part of the sheet with its top-left corner and zoom, and how large it is in screen pixels. */
export type Window = { view: View; size: Size }

/**
 * The part of the drawing that has to be painted to fill the screen. Objects that are shown in another place, such as
 * under the pointer during MOVE, come from there and not from what the screen shows. `move` is that change in screen
 * pixels. After a turn it is the box around that part. A move that squeezes everything onto a line or a point has no
 * part to come from, so it gets what the screen shows.
 */
export function sourceWindow(view: View, screen: Size, move?: Matrix): Window {
  const back = move && invert(move)
  if (!back) return { view, size: screen }
  const { width, height } = screen
  const corners = [{ x: 0, y: 0 }, { x: width, y: 0 }, { x: width, y: height }, { x: 0, y: height }].map((corner) => applyTo(back, corner))
  const [xs, ys] = [corners.map(({ x }) => x), corners.map(({ y }) => y)]
  const [left, top] = [Math.min(...xs), Math.min(...ys)]
  return {
    view: { k: view.k, x: view.x + left / view.k, y: view.y + top / view.k },
    size: { width: Math.max(...xs) - left, height: Math.max(...ys) - top },
  }
}
