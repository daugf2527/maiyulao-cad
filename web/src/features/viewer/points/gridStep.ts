import type { Point } from '../../../../shared/types.ts'

/** Closer lines than this would only be a grey haze. */
const MIN_PIXELS = 14
/** A heavier line after every five cells, as in AutoCAD. */
export const MAJOR = 5

/** The distance between grid lines that suits this zoom: 1, 2 or 5 times a power of ten. */
export function gridStep(worldPerPixel: number): number {
  const least = worldPerPixel * MIN_PIXELS
  const power = 10 ** Math.floor(Math.log10(least))
  return [1, 2, 5, 10].map((n) => n * power).find((step) => step >= least) ?? 10 * power
}

export const toGrid = ({ x, y }: Point, step: number): Point => ({ x: Math.round(x / step) * step, y: Math.round(y / step) * step })
