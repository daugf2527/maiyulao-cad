import { useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { DimStyle, Entity, Settings } from '../../../shared/types'
import { queries } from '../../lib/queries'
import { setSteps, type History } from '../edit/history'
import type { PendingEdit } from '../edit/useEditing'
import { BY_BLOCK, BY_LAYER, differs, lookOf, settingsOf } from '../properties/look'

const TEXTS = new Set(['TEXT', 'MTEXT'])
/** Offered until the drawing was read. Every drawing has these two. */
const FIRST = [BY_LAYER.lineType, 'Continuous']
const NO_STYLES: DimStyle[] = []

type Options = {
  docId: string
  layout: string
  /** False while more urgent answers, such as the picture, are still on their way. */
  ready: boolean
  selection: Entity[]
  history: History | null
  pending: PendingEdit[]
}

const MAX_SCOPED_HANDLES = 1000

/** The colour, line type, line weight and text of the selected objects, with the changes that are still on their way. */
export function useProperties({ docId, layout, ready, selection, history, pending }: Options) {
  const scopedHandles = useMemo(
    () => (selection.length > 0 && selection.length <= MAX_SCOPED_HANDLES
      ? selection.map((e) => e.handle_hex).sort()
      : undefined),
    [selection],
  )
  const enabled = ready && layout.length > 0 && selection.length > 0
  const { data, isPending } = useQuery({ ...queries.properties(docId, layout, scopedHandles), enabled })
  // Header metadata (line types, dim styles, display flags) never scans entities.
  const { data: first } = useQuery({ ...queries.propertiesMeta(history?.root ?? docId), enabled: ready })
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
  const block = selection.length === 1 && selection[0]!.etype === 'INSERT' ? selection[0]!.handle_hex : null
  const fields = ((block && data?.own[block]?.fields) || []).map(({ tag, value }) => ({ tag, value: set.get(block!)?.attributes?.[tag] ?? value }))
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
    /** The texts of the one block that is selected, if any. */
    fields,
    /** True until the values are known, or could not be read. */
    loading: isPending,
    showWeights: first?.showWeights ?? false,
    inchPatterns: first?.inchPatterns,
    lineTypes: useMemo(() => {
      const names = first?.lineTypes.filter((name) => name.toLowerCase() !== BY_BLOCK.lineType.toLowerCase()) ?? []
      return names.length > 0 ? names : FIRST
    }, [first]),
    dimStyles: first?.dimStyles ?? NO_STYLES,
    /** The dimension style that the drawing uses. */
    dimStyle: first?.dimStyle,
    /** The objects that these values would change. */
    changedBy: (settings: Settings) =>
      selection.filter((_, i) =>
        settings.attributes ? fields.some(({ tag, value }) => (settings.attributes![tag] ?? value) !== value)
        : settings.value !== undefined ? settings.value !== text?.value
        : differs(looks[i]!, settings),
      ),
  }
}
