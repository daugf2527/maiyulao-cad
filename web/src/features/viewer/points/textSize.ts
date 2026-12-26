import type { Justify, Point } from '../../../../shared/types.ts'

/** A drawing gives the height of a capital letter, and the CLI's picture uses a font this much larger. */
export const FONT_PER_HEIGHT = 1.28

/** Smaller letters than this, in pixels, cannot be read while typing. */
export const MIN_FONT = 11

/** The font size on the screen for text of this height in the drawing. */
export const fontSize = (height: number, place: (p: Point) => Point) =>
  Math.abs(place({ x: 0, y: height }).y - place({ x: 0, y: 0 }).y) * FONT_PER_HEIGHT

const ACROSS = { L: 0, C: 0.5, R: 1 }
/** How far the letters stand below their point, in text heights. Letters such as g go about a third lower than the line. */
const DOWN = { T: 1, M: 0.5, B: -1 / 3 }

/** How much of the width is left of the point, and how far below it the line is that the letters stand on. */
export function placeOf(justify: Justify = 'L'): { across: number; down: number } {
  const across = ACROSS[justify.at(-1) as keyof typeof ACROSS]
  return { across, down: justify.length > 1 ? DOWN[justify[0] as keyof typeof DOWN] : 0 }
}
