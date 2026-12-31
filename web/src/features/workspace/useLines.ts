import { useMemo } from 'react'
import { leaves } from '../../../shared/matrix'
import type { SnapGeometry } from '../../../shared/types'
import { curveFinder } from '../../lib/curves'
import { changedSince, type History } from '../edit/history'
import type { PendingEdit } from '../edit/useEditing'

type Options = {
  /** The exact lines that were read last, and the version that they are from. */
  known: { id: string; geometry: SnapGeometry } | undefined
  /** The older version of a comparison, when that one is on screen. */
  before: string | null
  history: History | null
  pending: PendingEdit[]
  hidden: ReadonlySet<string>
}

const SAME = { added: [], gone: [] }

/** The exact lines of the sheet. Those of an older version still work, together with what is known to be different since. */
export function useLines({ known, before, history, pending, hidden }: Options) {
  const id = known?.id
  const since = useMemo(() => {
    if (!id || !history) return null
    return before === null ? changedSince(history, id) : before === id ? SAME : null
  }, [id, before, history])
  const lines = since ? known?.geometry : undefined
  const gone = useMemo(() => {
    const leaving = pending.flatMap(({ edit, targets }) =>
      edit.action.op !== 'add' && leaves(edit.action) ? targets.map((target) => target.handle_hex) : [],
    )
    return new Set([...(since?.gone ?? []), ...leaving])
  }, [since, pending])
  const finder = useMemo(() => (lines ? curveFinder(lines, { hidden, gone }) : null), [lines, hidden, gone])
  return { lines, gone, finder, added: since?.added ?? SAME.added }
}
