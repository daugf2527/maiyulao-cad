import type { Doc } from '../../../shared/types.ts'

/** Every version of the open drawing. The CLI makes a new file for each edit, so undo only steps back. */
export type History = {
  versions: Doc[]
  index: number
  /** The version that was opened or saved last. */
  saved: string
  /** Stays the same for the whole time a drawing is open. */
  root: string
}
type Change = { history: History; dropped: Doc[] }

const MAX_VERSIONS = 60
const MAX_BYTES = 1024 ** 3

export const startHistory = (doc: Doc): History => ({ versions: [doc], index: 0, saved: doc.id, root: doc.id })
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
export function pushVersion(history: History, doc: Doc): Change {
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
  return { history: { ...history, versions, index: versions.length - 1 }, dropped: [...kept.slice(0, first), ...undone] }
}
