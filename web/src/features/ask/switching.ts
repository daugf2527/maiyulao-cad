import { useSyncExternalStore } from 'react'
import type { ProgramId } from '../../../shared/chat.ts'

/** Why the program cannot be changed now. */
export type Lock = 'answer' | 'question' | 'draft'
/** What the menu has to know about the chat. `program` is the one of a chat that has begun. */
type Chat = { program?: ProgramId; locked?: Lock }

let now: Chat = {}
const watchers = new Set<() => void>()
const choosers = new Set<(program: ProgramId) => void>()

function watch(changed: () => void) {
  watchers.add(changed)
  return () => void watchers.delete(changed)
}

export const useChatNow = () => useSyncExternalStore(watch, () => now)

export function tellChat(next: Chat) {
  if (next.program === now.program && next.locked === now.locked) return
  now = next
  watchers.forEach((changed) => changed())
}

/** The person chose a program. Only that starts a new chat, never what a program or another window says. */
export const choose = (program: ProgramId) => choosers.forEach((chosen) => chosen(program))

export function onChoice(chosen: (program: ProgramId) => void) {
  choosers.add(chosen)
  return () => void choosers.delete(chosen)
}
