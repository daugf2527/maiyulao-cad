import { useEffect, useEffectEvent, useRef, useState } from 'react'
import { leaves } from '../../../shared/matrix'
import type { EditAction, EditRequest } from '../../../shared/types'
import { api } from '../../lib/api'
import type { Doc } from '../../lib/types'
import { canRedo, canUndo, currentOf, isUnsaved, markSaved, pushVersion, startHistory, step, type History, type Version } from './history'

const forget = (docs: Doc[]) => docs.forEach((doc) => api.forget(doc.id))

/** What to remember about an edit. `handles` are the objects that the CLI did change. */
function difference(action: EditAction, handles: string[]): Partial<Version> {
  if (action.op === 'add') return { added: action }
  if (action.op === 'set') {
    const { op: _, ...settings } = action
    return { set: { handles, settings } }
  }
  return leaves(action) ? { gone: handles } : {}
}

/** The open drawing with all its versions. Versions that can no longer be reached are deleted from the disk. */
export function useHistory() {
  const [history, setHistory] = useState<History | null>(null)
  // An edit takes a moment, so its answer must look at the versions as they are then, not as they were at the click.
  const latest = useRef(history)
  const change = (next: History) => {
    latest.current = next
    setHistory(next)
  }
  const unsaved = history !== null && isUnsaved(history)

  useEffect(() => {
    if (!unsaved) return
    const warn = (event: BeforeUnloadEvent) => event.preventDefault()
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [unsaved])

  const onLeave = useEffectEvent((event: PageTransitionEvent) => {
    // A persisted page can come back with the Back button, and still needs its drawing.
    if (!event.persisted && history) forget(history.versions)
  })
  useEffect(() => {
    window.addEventListener('pagehide', onLeave)
    return () => window.removeEventListener('pagehide', onLeave)
  }, [])

  const move = (by: 1 | -1) => latest.current && change(step(latest.current, by))
  return {
    history,
    doc: history && currentOf(history),
    unsaved,
    /** True when the drawing on screen is not the file that was opened. */
    edited: history !== null && currentOf(history).id !== history.root,
    canUndo: history !== null && canUndo(history),
    canRedo: history !== null && canRedo(history),
    undo: () => move(-1),
    redo: () => move(1),
    open: (doc: Doc) => {
      if (latest.current) forget(latest.current.versions)
      change(startHistory(doc))
    },
    /** Changes the newest version and returns the handles the CLI left alone. */
    apply: async (request: EditRequest) => {
      const start = latest.current!
      const { doc, skipped } = await api.edit(currentOf(start).id, request)
      if (latest.current!.root !== start.root) {
        forget([doc])
        return []
      }
      const { action, targets } = request
      const left = new Set(skipped)
      const changed = targets.flatMap(({ handle_hex }) => (left.has(handle_hex) ? [] : [handle_hex]))
      const { history: next, dropped } = pushVersion(latest.current!, { ...doc, ...difference(action, changed) })
      forget(dropped)
      change(next)
      return skipped
    },
    /** Saves the drawing on screen as a new file, and returns its name. */
    save: async () => {
      const { id } = currentOf(latest.current!)
      const name = await api.export(id, { kind: 'drawing', layout: 'Model', notes: [], includeAudit: false })
      change(markSaved(latest.current!, id))
      return name
    },
  }
}
export type Edits = ReturnType<typeof useHistory>
