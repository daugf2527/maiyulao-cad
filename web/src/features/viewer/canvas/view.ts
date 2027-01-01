import type { Matrix } from '../../../../shared/matrix.ts'
import type { Box, Drawing, Point } from '../../../../shared/types.ts'

/** What part of the drawing is on screen: top-left corner in drawing pixels, and zoom. */
export type View = { x: number; y: number; k: number }
export type Size = { width: number; height: number }
export type Sheet = Pick<Drawing, 'bbox' | 'width' | 'height'>

const span = (value: number) => (Math.abs(value) > 0 ? value : 1)

export function worldToSheet(sheet: Sheet, p: Point): Point {
  const [xmin, ymin, xmax, ymax] = sheet.bbox
  return {
    x: ((p.x - xmin) / span(xmax - xmin)) * sheet.width,
    y: ((ymax - p.y) / span(ymax - ymin)) * sheet.height,
  }
}

export function sheetToWorld(sheet: Sheet, p: Point): Point {
  const [xmin, ymin, xmax, ymax] = sheet.bbox
  return {
    x: xmin + (p.x / sheet.width) * (xmax - xmin),
    y: ymax - (p.y / sheet.height) * (ymax - ymin),
  }
}

export const toScreen = (view: View, p: Point): Point => ({ x: (p.x - view.x) * view.k, y: (p.y - view.y) * view.k })
export const fromScreen = (view: View, p: Point): Point => ({ x: p.x / view.k + view.x, y: p.y / view.k + view.y })

/** Zooms around a screen point, so whatever is under the pointer stays there. */
export function zoomAt(view: View, at: Point, factor: number, limits: [number, number]): View {
  const k = Math.min(limits[1], Math.max(limits[0], view.k * factor))
  const fixed = fromScreen(view, at)
  return { k, x: fixed.x - at.x / k, y: fixed.y - at.y / k }
}

/**
 * The closest two touches are taken to be when zooming, in screen pixels. Touches that come nearer than this
 * (a pen and a finger can) would otherwise turn a tiny distance into a huge zoom in one frame.
 */
export const MIN_PINCH_GAP = 0.5

/** Two fingers moved: the place between them stays between them, and the picture grows with their distance. */
export function pinchView(view: View, from: readonly [Point, Point], to: readonly [Point, Point], limits: [number, number]): View {
  const gap = ([a, b]: readonly [Point, Point]) => Math.hypot(a.x - b.x, a.y - b.y)
  const middle = ([a, b]: readonly [Point, Point]): Point => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 })
  const [start, end] = [middle(from), middle(to)]
  // Fingers that started in one place give no distance to compare with: they only move the picture.
  const before = gap(from)
  // Both distances share one floor, so the frames of a pinch still multiply to its first and last distance
  // even when the touches nearly meet on the way, and no single frame zooms by more than its distance allows.
  const floored = (distance: number) => Math.max(distance, MIN_PINCH_GAP)
  const zoomed = zoomAt(view, start, before > 0 ? floored(gap(to)) / floored(before) : 1, limits)
  return { ...zoomed, x: zoomed.x - (end.x - start.x) / zoomed.k, y: zoomed.y - (end.y - start.y) / zoomed.k }
}

export function fitRect(rect: { x: number; y: number; width: number; height: number }, screen: Size, pad: number): View {
  const k = Math.min(
    Math.max(1, screen.width - pad * 2) / Math.max(rect.width, 1e-6),
    Math.max(1, screen.height - pad * 2) / Math.max(rect.height, 1e-6),
  )
  return {
    k,
    x: rect.x + rect.width / 2 - screen.width / 2 / k,
    y: rect.y + rect.height / 2 - screen.height / 2 / k,
  }
}

export function boxToSheet(sheet: Sheet, box: Box) {
  const a = worldToSheet(sheet, { x: box[0], y: box[3] })
  const b = worldToSheet(sheet, { x: box[2], y: box[1] })
  return { x: a.x, y: a.y, width: b.x - a.x, height: b.y - a.y }
}

/** Keeps the same place on screen when another version with a different size is shown. */
export function carryView(from: Sheet, to: Sheet, view: View, screen: Size): View {
  const center = fromScreen(view, { x: screen.width / 2, y: screen.height / 2 })
  const next = worldToSheet(to, sheetToWorld(from, center))
  const scale = (sheet: Sheet) => sheet.width / span(sheet.bbox[2] - sheet.bbox[0])
  const k = (view.k * scale(from)) / scale(to)
  return { k, x: next.x - screen.width / 2 / k, y: next.y - screen.height / 2 / k }
}

/** How much of the drawing one screen pixel covers. */
export const worldPerPixel = (sheet: Sheet, view: View) => span(sheet.bbox[2] - sheet.bbox[0]) / sheet.width / view.k

/** The same view as an SVG transform, for shapes that are kept in sheet coordinates. */
export const transformOf = (view: View) => `matrix(${view.k} 0 0 ${view.k} ${-view.x * view.k} ${-view.y * view.k})`

/** The same change for a picture that shows a place p of the drawing at `scale * p + start`. */
function matrixIn([a, b, c, d, e, f]: Matrix, scale: Point, start: Point): Matrix {
  const [up, across] = [(b * scale.y) / scale.x, (c * scale.x) / scale.y]
  return [a, up, across, d, scale.x * e + start.x - a * start.x - across * start.y, scale.y * f + start.y - up * start.x - d * start.y]
}
/** A change of the drawing, on the sheet. Up is positive in a drawing and negative on a sheet. */
export function matrixOnSheet({ bbox: [xmin, ymin, xmax, ymax], width, height }: Sheet, matrix: Matrix): Matrix {
  const scale = { x: width / span(xmax - xmin), y: -height / span(ymax - ymin) }
  return matrixIn(matrix, scale, { x: -xmin * scale.x, y: -ymax * scale.y })
}
export const matrixOnScreen = (sheet: Sheet, { x, y, k }: View, matrix: Matrix): Matrix =>
  matrixIn(matrixOnSheet(sheet, matrix), { x: k, y: k }, { x: -x * k, y: -y * k })
