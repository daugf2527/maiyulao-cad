import type { Point } from '../../../../shared/types.ts'

/** A drawing gives the height of a capital letter, and the CLI's picture uses a font this much larger. */
const FONT_PER_HEIGHT = 1.28

/** The font size on the screen for text of this height in the drawing. */
export const fontSize = (height: number, place: (p: Point) => Point) =>
  Math.abs(place({ x: 0, y: height }).y - place({ x: 0, y: 0 }).y) * FONT_PER_HEIGHT
