import { useMemo, useState } from 'react'
import { useMutation } from '@tanstack/react-query'
import type { AddAction, EditTarget } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import { errorText } from '../../lib/api'
import type { Edit, Entity, Notify } from '../../lib/types'
import type { Edits } from './useHistory'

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

  const job = useMutation({
    // One at a time, because every edit starts from the version that the one before it made.
    scope: { id: 'edit' },
    mutationFn: ({ edit, targets }: PendingEdit) => edits.apply({ action: edit.action, targets }),
    onSuccess: (skipped, done) => {
      setFinished((all) => [...all, done])
      if (skipped.length === 0) return
      notify(t.edit.partly(skipped.length, done.targets.length), { bad: true, action: { label: t.commands.undo, run: undo } })
    },
    onError: (error) => notify(errorText(error, t), { bad: true }),
    onSettled: (_, __, done) => setRunning((all) => all.filter((other) => other !== done)),
  })
  const travel = (go: () => void) => {
    if (job.isPending) return
    setFinished([])
    go()
  }
  const undo = () => travel(edits.undo)
  const pending = useMemo(() => (settling ? [...finished, ...running] : running), [settling, finished, running])

  return {
    busy: job.isPending,
    pending,
    /** `entities` are the selected objects. A change that names its own objects does not need them. */
    change: (edit: PendingEdit['edit'], entities: Entity[]) => {
      const chosen = ('targets' in edit && edit.targets) || entities
      const targets = chosen.map(({ handle_hex, etype, block }: EditTarget) => ({ handle_hex, etype, block }))
      const next = { edit, entities, targets }
      if (!settling) setFinished([])
      setRunning((all) => [...all, next])
      job.mutate(next)
    },
    undo,
    redo: () => travel(edits.redo),
  }
}
