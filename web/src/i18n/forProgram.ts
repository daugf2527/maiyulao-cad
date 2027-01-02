import type { ProgramId } from '../../shared/chat.ts'
import type { Messages } from './en.ts'

const made = new WeakMap<Messages, Messages>()

/**
 * The texts as they are written name Claude, the first program. While Antigravity answers, the ones that do are
 * replaced by its own.
 */
export function forProgram(t: Messages, program?: ProgramId): Messages {
  if (program !== 'agy') return t
  const known = made.get(t)
  if (known) return known
  const { ask: { ai, badFile, ...ask }, live, errors } = t.antigravity
  const words: Messages = {
    ...t,
    ask: { ...t.ask, ...ask, ai: { ...t.ask.ai, ...ai }, badFile: { ...t.ask.badFile, ...badFile } },
    live: { ...t.live, ...live },
    errors: { ...t.errors, ...errors },
  }
  made.set(t, words)
  return words
}
