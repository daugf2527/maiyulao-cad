import { isTiny } from '../../../shared/textHeight.ts'
import type { DimStyle } from '../../../shared/types.ts'
import type { Known } from './steps.ts'

/** Nobody sees a change smaller than this share of the text's height, so a size needs no more decimals than that. */
const SEEN = 0.2
const MOST_DECIMALS = 3
/** Another style of the drawing fits when its text is at most this many times larger or smaller than the usual one. */
const CLOSE = 2

/** As few as show the real size, and enough for the size of this drawing: none in millimetres, some in metres. */
function decimalsFor(size: number, height: number): number {
  const least = Math.min(MOST_DECIMALS, Math.max(0, Math.ceil(-Math.log10(height * SEEN))))
  for (let decimals = least; decimals < MOST_DECIMALS; decimals++) {
    if (Math.abs(size - Number(size.toFixed(decimals))) < 10 ** -MOST_DECIMALS / 2) return decimals
  }
  return MOST_DECIMALS
}

/**
 * The style for a new dimension. Many drawings only have one for paper size, and its text is too small to read in Model.
 * Then another style of the drawing takes its place, or a new one that comes with the dimension. No style is ever changed.
 */
export function readable(wanted: DimStyle, size: number, { dimStyles, textHeight }: Pick<Known, 'dimStyles' | 'textHeight'>): { style: DimStyle; isNew: boolean } {
  if (!isTiny(wanted.height, textHeight)) return { style: wanted, isNew: false }
  const height = Number(textHeight.toPrecision(3))
  const decimals = decimalsFor(size, height)
  const off = (style: DimStyle) => Math.abs(Math.log(style.height / height))
  const [found] = dimStyles.filter((style) => off(style) <= Math.log(CLOSE) && style.decimals >= decimals).sort((a, b) => off(a) - off(b))
  if (found) return { style: found, isNew: false }
  const plain = `DIM_${height}${decimals > 0 ? `_${decimals}` : ''}`
  const taken = new Set(dimStyles.map(({ name }) => name.toUpperCase()))
  let name = plain
  for (let i = 2; taken.has(name.toUpperCase()); i++) name = `${plain}-${i}`
  // The CLI makes it from "Standard" (`styles` in drawing/dimensions.rs), and names of styles are the same in any case.
  const { comma = false, isLevel } = dimStyles.find((style) => style.name.toUpperCase() === 'STANDARD') ?? {}
  return { style: { name, height, decimals, comma, ...(isLevel && { isLevel }) }, isNew: true }
}

/** Whether the number of a new upright size stays level. It then lies across the lines beside it, and needs more room. */
export function hasLevelNumbers({ dimStyles, dimStyle }: Pick<Known, 'dimStyles' | 'dimStyle'>, textHeight: number): boolean {
  const wanted = dimStyles.find(({ name }) => name === dimStyle)
  // Which style a size gets can also depend on its decimals.
  return wanted !== undefined && [1, 1 / 3].some((size) => readable(wanted, size, { dimStyles, textHeight }).style.isLevel)
}
