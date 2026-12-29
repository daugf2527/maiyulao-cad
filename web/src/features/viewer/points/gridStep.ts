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

/**
 * The most lines that fit across `pixels` when no two are closer than `MIN_PIXELS`, which `gridStep` keeps to.
 * Lines in a span of `pixels / MIN_PIXELS` cells number at most its floor plus one; the ceiling also absorbs the
 * float64 error of the screen-to-world conversion.
 */
export const gridLimit = (pixels: number) => (Number.isFinite(pixels) && pixels > 0 ? Math.ceil(pixels / MIN_PIXELS) + 1 : 0)

/**
 * Integer grid-line indices covering `[low, high]`. Empty when float64 ULP at `low`/`high` cannot separate `step`, or
 * when more than `limit` lines would be needed: such a grid is too dense to display (AutoCAD says the same) and is
 * never built line by line.
 */
export function gridTicks(low: number, high: number, step: number, limit: number): number[] {
  if (!Number.isFinite(low) || !Number.isFinite(high) || !Number.isFinite(step) || step <= 0 || high < low) return []
  if (low + step === low || high + step === high) return []
  const start = Math.ceil(low / step)
  const end = Math.floor(high / step)
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || end < start) return []
  const count = end - start + 1
  if (!(count <= limit)) return []
  const out: number[] = new Array(count)
  for (let n = 0; n < count; n += 1) out[n] = start + n
  return out
}

export const toGrid = ({ x, y }: Point, step: number): Point => ({ x: Math.round(x / step) * step, y: Math.round(y / step) * step })
