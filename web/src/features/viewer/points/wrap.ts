import { labelWidth } from './labelWidth.ts'

/** Breaks a text into lines about as wide as the box, only for showing one that the CLI does not have yet. A box of no width breaks nothing. */
export function wrap(text: string, fontSize: number, width: number): string[] {
  if (width <= 0) return text.split('\n')
  return text.split('\n').flatMap((paragraph) => {
    const lines: string[] = []
    let line = ''
    let used = 0
    // Chinese may break after every character, and other words stay whole.
    for (const word of paragraph.match(/[\u2e80-\u{10ffff}]|[^\s\u2e80-\u{10ffff}]*\s*/gu) ?? []) {
      if (line !== '' && used + labelWidth(word.trimEnd(), fontSize, 0) > width) {
        lines.push(line.trimEnd())
        line = ''
        used = 0
      }
      line += word
      used += labelWidth(word, fontSize, 0)
    }
    return [...lines, line.trimEnd()]
  })
}
