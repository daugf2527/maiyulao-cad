import { MAX_LONG_TEXT, MAX_TEXT } from '../../../../shared/types.ts'

export type Kind = { /** With several lines. */ long?: boolean }
/** Which limit a text went over. */
export type Refusal = 'long' | 'line'

/** How many letters fit, with one line or with several. */
export const limitOf = ({ long }: Kind) => (long ? MAX_LONG_TEXT : MAX_TEXT)

/**
 * What is left of a typed or pasted text once everything is gone that the CLI does not take.
 * New letters end at the caret, so what is too much is taken from there, and the rest of the text stays.
 */
export function clean(typed: string, { long }: Kind, caret = typed.length): { text: string; caret: number; refused: Refusal | null } {
  // The CLI takes no tabs and the like, and a space in their place changes nothing that anybody can see.
  const visible = typed.replace(long ? /[^\P{Cc}\n]/gu : /\p{Cc}/gu, ' ')
  const max = limitOf({ long })
  const over = visible.length - max
  if (over <= 0) return { text: visible, caret, refused: null }
  // An emoji takes two places, and half of one is no text.
  const before = visible.slice(0, Math.max(0, caret - over)).replace(/[\ud800-\udbff]$/, '')
  return { text: (before + visible.slice(caret)).slice(0, max), caret: before.length, refused: long ? 'long' : 'line' }
}
