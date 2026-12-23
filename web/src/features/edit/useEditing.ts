import { useState } from 'react'
import { useMutation } from '@tanstack/react-query'
import type { EditAction } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import { errorText } from '../../lib/api'
import type { Entity, Notify } from '../../lib/types'
import type { Edits } from './useHistory'

/** A change that is on its way. The page draws it at once, and the CLI's picture replaces it. */
export type PendingEdit = { action: EditAction; entities: Entity[] }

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
    mutationFn: ({ action, entities }: PendingEdit) =>
      edits.apply({ action, targets: entities.map(({ handle_hex, etype, block }) => ({ handle_hex, etype, block })) }),
    onSuccess: (skipped, edit) => {
      setFinished((all) => [...all, edit])
      if (skipped.length === 0) return
      notify(t.edit.partly(skipped.length, edit.entities.length), { bad: true, action: { label: t.commands.undo, run: undo } })
    },
    onError: (error) => notify(errorText(error, t), { bad: true }),
    onSettled: (_, __, edit) => setRunning((all) => all.filter((other) => other !== edit)),
  })
  const travel = (go: () => void) => {
    if (job.isPending) return
    setFinished([])
    go()
  }
  const undo = () => travel(edits.undo)

  return {
    busy: job.isPending,
    pending: settling ? [...finished, ...running] : running,
    change: (action: EditAction, entities: Entity[]) => {
      const edit = { action, entities }
      if (!settling) setFinished([])
      setRunning((all) => [...all, edit])
      job.mutate(edit)
    },
    undo,
    redo: () => travel(edits.redo),
  }
}
