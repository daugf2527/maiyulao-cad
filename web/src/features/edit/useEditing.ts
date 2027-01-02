import { useMemo, useRef, useState } from 'react'
import { useMutation } from '@tanstack/react-query'
import type { AddAction, EditTarget } from '../../../shared/types.ts'
import { useI18n } from '../../i18n/useI18n.ts'
import { errorText } from '../../lib/api.ts'
import type { Edit, Entity, Notify } from '../../lib/types.ts'
import type { Edits } from './useHistory.ts'

/** A change that is on its way. The page draws it at once, and the CLI's picture replaces it. */
export type PendingEdit = { edit: Edit | { action: AddAction }; entities: Entity[]; targets: EditTarget[] }

type Options = {
  edits: Edits
  /** True until the picture of the newest version is on screen. */
  settling: boolean
  notify: Notify
}

export function useEditing({ edits, settling, notify }: Options) {
  const { t } = useI18n()
  const [running, setRunning] = useState<PendingEdit[]>([])
  const [finished, setFinished] = useState<PendingEdit[]>([])
  /** Undone before the CLI was ready with them. */
  const withdrawn = useRef(new WeakSet<PendingEdit>())

  const job = useMutation({
    // One at a time, because every edit starts from the version that the one before it made.
    scope: { id: 'edit' },
    mutationFn: async (next: PendingEdit & { root: string }) => {
      if (withdrawn.current.has(next)) return []
      const skipped = await edits.apply({ action: next.edit.action, targets: next.targets }, next.root)
      if (!skipped) return []
      // It steps back here, before the next edit starts from the wrong version.
      if (withdrawn.current.has(next)) edits.undo()
      return skipped
    },
    onSuccess: (skipped, done) => {
      if (withdrawn.current.has(done)) return
      setFinished((all) => [...all, done])
      if (skipped.length === 0) return
      notify(t.edit.partly(skipped.length, done.targets.length), { bad: true, action: { label: t.commands.undo, run: undo } })
    },
    onError: (error, failed) => !withdrawn.current.has(failed) && notify(errorText(error, t), { bad: true }),
    onSettled: (_, __, done) => setRunning((all) => all.filter((other) => other !== done)),
  })
  const travel = (go: () => void) => {
    if (job.isPending) return false
    setFinished([])
    go()
    return true
  }
  /** Returns false when there is nothing to undo. An edit that is still on its way disappears at once. */
  const undo = () => {
    const last = running.at(-1)
    if (!last) return edits.canUndo && travel(edits.undo)
    withdrawn.current.add(last)
    setRunning((all) => all.filter((other) => other !== last))
    return true
  }
  const pending = useMemo(() => (settling ? [...finished, ...running] : running), [settling, finished, running])

  return {
    canUndo: running.length > 0 || (edits.canUndo && !job.isPending),
    canRedo: edits.canRedo && !job.isPending,
    pending,
    /** A change is still on its way to the CLI. */
    changing: running.length > 0,
    /** `entities` are the selected objects. A change that names its own objects does not need them. */
    change: (edit: PendingEdit['edit'], entities: Entity[]) => {
      const chosen = ('targets' in edit && edit.targets) || entities
      const targets = chosen.map(({ handle_hex, etype, block }: EditTarget) => ({ handle_hex, etype, block }))
      const next = { edit, entities, targets, root: edits.history!.root }
      if (!settling) setFinished([])
      setRunning((all) => [...all, next])
      edits.expect(job.mutateAsync(next))
    },
    /** What the AI drew becomes a version of its own, so one undo takes all of it back. */
    adopt: (...version: Parameters<Edits['adopt']>) => {
      setFinished([])
      return edits.adopt(...version)
    },
    undo,
    redo: () => void travel(edits.redo),
  }
}
