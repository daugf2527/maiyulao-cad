import type { AddAction, Doc } from '../../../shared/types.ts'
import type { SetStep } from '../../lib/types.ts'

/** `added`, `gone` and `set` say what is different from the version before it. An object that moved or changed shape is also gone. */
export type Version = Doc & { added?: AddAction[]; gone?: string[]; set?: SetStep }
/** Every version of the open drawing. The CLI makes a new file for each edit, so undo only steps back. */
export type History = {
  versions: Version[]
  index: number
  /** The version that was opened or saved last. */
  saved: string
  /** Stays the same for the whole time a drawing is open. */
  root: string
  /** Versions before the first one here, which are deleted. What is on screen came from them. */
  older: string[]
}
type Change = { history: History; dropped: Doc[] }

const MAX_VERSIONS = 60
const MAX_BYTES = 1024 ** 3

/** What is different from an older version, or null when the drawing on screen did not come from that one. */
export function changedSince({ versions, index }: History, id: string): { added: AddAction[]; gone: string[] } | null {
  const since = versions.findIndex((version) => version.id === id)
  if (since < 0 || since > index) return null
  const later = versions.slice(since + 1, index + 1)
  return { added: later.flatMap(({ added }) => added ?? []), gone: later.flatMap(({ gone }) => gone ?? []) }
}

/** Everything that was set up to the version on screen, the oldest first. */
export const setSteps = ({ versions, index }: History): SetStep[] => versions.slice(0, index + 1).flatMap(({ set }) => set ?? [])

export const startHistory = (doc: Doc): History => ({ versions: [doc], index: 0, saved: doc.id, root: doc.id, older: [] })
/** Whether a version belongs to the same row as the one on screen. In any other, a handle can be another object. */
export const isInRow = ({ versions, older }: History, id: string) => versions.some((version) => version.id === id) || older.includes(id)
export const currentOf = ({ versions, index }: History): Doc => versions[index]!
export const isUnsaved = (history: History) => currentOf(history).id !== history.saved
export const canUndo = ({ index }: History) => index > 0
export const canRedo = ({ versions, index }: History) => index < versions.length - 1
export const step = (history: History, by: 1 | -1): History => ({
  ...history,
  index: Math.min(history.versions.length - 1, Math.max(0, history.index + by)),
})
export const markSaved = (history: History, id: string): History => ({ ...history, saved: id })

/** Adds a version. What was undone is lost, as in every editor, and the oldest go when they use too much disk. */
export function pushVersion(history: History, doc: Version): Change {
  const kept = [...history.versions.slice(0, history.index + 1), doc]
  const undone = history.versions.slice(history.index + 1)
  let bytes = kept.reduce((sum, version) => sum + version.bytes, 0)
  let first = 0
  // The version before this one always stays, so one undo is always possible.
  while (first < kept.length - 2 && (kept.length - first > MAX_VERSIONS || bytes > MAX_BYTES)) {
    bytes -= kept[first]!.bytes
    first += 1
  }
  const versions = kept.slice(first)
  return { history: { ...history, versions, index: versions.length - 1, older: [...history.older, ...kept.slice(0, first).map(({ id }) => id)] }, dropped: [...kept.slice(0, first), ...undone] }
}
