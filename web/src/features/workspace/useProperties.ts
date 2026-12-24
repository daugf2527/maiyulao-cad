import { useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { Entity, Settings } from '../../../shared/types'
import { queries } from '../../lib/queries'
import { setSteps, type History } from '../edit/history'
import type { PendingEdit } from '../edit/useEditing'
import { BY_BLOCK, BY_LAYER, differs, lookOf, settingsOf } from '../properties/look'

const TEXTS = new Set(['TEXT', 'MTEXT'])
/** Offered until the drawing was read. Every drawing has these two. */
const FIRST = [BY_LAYER.lineType, 'Continuous']

type Options = {
  docId: string
  /** False while more urgent answers, such as the picture, are still on their way. */
  ready: boolean
  selection: Entity[]
  history: History | null
  pending: PendingEdit[]
}

/** The colour, line type, line weight and text of the selected objects, with the changes that are still on their way. */
export function useProperties({ docId, ready, selection, history, pending }: Options) {
  // The drawing that was opened is read early, so the first selection is answered at once. Later versions wait for one.
  const enabled = ready && (docId === history?.root || selection.length > 0)
  const { data, isPending } = useQuery({ ...queries.properties(docId), enabled })
  const set = useMemo(() => {
    const coming = pending.flatMap(({ edit: { action }, targets }) =>
      action.op === 'set' ? [{ handles: targets.map((target) => target.handle_hex), settings: action }] : [],
    )
    return settingsOf([...(history ? setSteps(history) : []), ...coming])
  }, [history, pending])
  const looks = useMemo(
    () => selection.map((entity) => lookOf(entity, data?.own ?? null, set.get(entity.handle_hex))),
    [selection, data, set],
  )
  const only = selection.length === 1 && TEXTS.has(selection[0]!.etype) ? selection[0]! : null
  const own = only && data?.own[only.handle_hex]
  const text = only && {
    handle: only.handle_hex,
    long: only.etype === 'MTEXT',
    styled: own?.styled === true && set.get(only.handle_hex)?.value === undefined,
    value: set.get(only.handle_hex)?.value ?? own?.text ?? only.text ?? '',
  }

  return {
    looks,
    /** The one text that is selected, if any. */
    text,
    /** True until the values are known, or could not be read. */
    loading: isPending,
    showWeights: data?.showWeights ?? false,
    lineTypes: useMemo(() => {
      const names = data?.lineTypes.filter((name) => name.toLowerCase() !== BY_BLOCK.lineType.toLowerCase()) ?? []
      return names.length > 0 ? names : FIRST
    }, [data]),
    /** The objects that these values would change. */
    changedBy: (settings: Settings) =>
      selection.filter((_, i) => (settings.value !== undefined ? settings.value !== text?.value : differs(looks[i]!, settings))),
  }
}
