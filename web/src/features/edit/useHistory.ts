import { useEffect, useEffectEvent, useRef, useState } from 'react'
import { leaves } from '../../../shared/matrix.ts'
import type { AddAction, EditAction, EditRequest } from '../../../shared/types.ts'
import { api, ApiError } from '../../lib/api.ts'
import type { Doc } from '../../lib/types.ts'
import { canRedo, canUndo, currentOf, isUnsaved, markSaved, pushVersion, startHistory, step, type History, type Version } from './history.ts'

const forget = (docs: Doc[]) => docs.forEach((doc) => api.forget(doc.id))

/** What to remember about an edit. `handles` are the objects that the CLI did change. */
function difference(action: EditAction, handles: string[]): Partial<Version> {
  if (action.op === 'add') return { added: [action] }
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
  /** The changes of this drawing that are still on their way. */
  const coming = useRef(new Set<Promise<unknown>>())
  // Record the decision to change something, not the time the CLI finishes it.
  const revision = useRef(0)
  const checkpoint = () => {
    const start = revision.current
    return () => revision.current === start
  }
  const [changes, setChanges] = useState(0)
  const unsaved = history !== null && (changes > 0 || isUnsaved(history))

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

  const move = (by: 1 | -1) => {
    revision.current++
    if (latest.current) change(step(latest.current, by))
  }
  return {
    history,
    checkpoint,
    doc: history && currentOf(history),
    unsaved,
    /** A new drawing has no original, even before its first edit. */
    canSave: history !== null && (changes > 0 || !!currentOf(history).isNew || currentOf(history).id !== history.root),
    canUndo: history !== null && canUndo(history),
    canRedo: history !== null && canRedo(history),
    undo: () => move(-1),
    redo: () => move(1),
    open: (doc: Doc) => {
      if (latest.current) forget(latest.current.versions)
      revision.current++
      coming.current = new Set()
      setChanges(0)
      change(startHistory(doc))
    },
    /** A change that begins now or later. Until it is over, the drawing has something to save. */
    expect: (work: Promise<unknown>) => {
      const mine = coming.current
      revision.current++
      mine.add(work)
      setChanges(mine.size)
      const done = () => {
        mine.delete(work)
        if (mine === coming.current) setChanges(mine.size)
      }
      void work.then(done, done)
    },
    /** Changes the newest version and returns the handles the CLI left alone. Null when the drawing with this `root` is not open any more. */
    apply: async (request: EditRequest, root: string) => {
      const isClosed = () => latest.current!.root !== root
      if (isClosed()) return null
      const answer = await api.edit(currentOf(latest.current!).id, request).catch((error: unknown) => {
        // Nobody waits for it, and its drawing is gone.
        if (isClosed()) return null
        throw error
      })
      if (!answer) return null
      const { doc, skipped } = answer
      if (isClosed()) {
        forget([doc])
        return null
      }
      const { action, targets } = request
      const left = new Set(skipped)
      const changed = targets.flatMap(({ handle_hex }) => (left.has(handle_hex) ? [] : [handle_hex]))
      const { history: next, dropped } = pushVersion(latest.current!, { ...doc, ...difference(action, changed) })
      forget(dropped)
      change(next)
      return skipped
    },
    /** Makes a version the newest one that the AI drew on top of `from`. Returns false when another version is on screen by now. */
    adopt: (doc: Doc, from: string, added: AddAction[]) => {
      if (!latest.current || currentOf(latest.current).id !== from) {
        forget([doc])
        return false
      }
      const { history: next, dropped } = pushVersion(latest.current, { ...doc, added })
      forget(dropped)
      change(next)
      return true
    },
    /** Saves the drawing on screen as a new file, and returns its name. */
    save: async (kind: 'drawing' | 'dxf' = 'drawing') => {
      const mine = coming.current
      // A rejected edit must also stop Save and open.
      await Promise.all(mine)
      if (mine !== coming.current) throw new ApiError('CANCELLED', 'The drawing was closed.')
      const { id } = currentOf(latest.current!)
      const name = await api.export(id, { kind, layout: 'Model', notes: [], includeAudit: false })
      if (mine !== coming.current) throw new ApiError('CANCELLED', 'The drawing was closed.')
      if (kind === 'drawing') change(markSaved(latest.current!, id))
      return name
    },
  }
}
export type Edits = ReturnType<typeof useHistory>
