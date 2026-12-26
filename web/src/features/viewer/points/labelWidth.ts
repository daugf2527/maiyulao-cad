/** From here on are Chinese, Japanese and Korean characters, which are as wide as they are tall. */
const FIRST_WIDE = '\u2e80'
const NARROW = 0.6
const PADDING = 14

/** About how wide a label in the drawing must be. SVG has no box that grows with its text. */
export const labelWidth = (text: string, fontSize: number, padding = PADDING) =>
  [...text].reduce((width, letter) => width + fontSize * (letter >= FIRST_WIDE ? 1 : NARROW), padding)
