import type { Session } from './adapter.ts'

/**
 * What the AI remembers after one question. The next one goes on in a copy of it, so this one stays as it is, and the
 * person can go back to it.
 */
export type Memory = {
  /** What was there before this question. */
  before?: Memory
  /** Not there when the AI did not begin. */
  session?: Session
  /** What the answer was about. Not known after an answer that was stopped, because the AI may remember a part of it. */
  seen?: string
  /** The answer was complete, so there is something to lose. */
  isComplete?: boolean
}

/** The AI program does not have this one any more, so nothing goes on from here, or from what was before it. */
export function forgetUntil(memory: Memory) {
  for (let one: Memory | undefined = memory; one; one = one.before) one.session = undefined
}

/** The newest one that the AI program has. */
export function lastBegun(memory: Memory | undefined): Memory | undefined {
  let found = memory
  while (found && !found.session) found = found.before
  return found
}
