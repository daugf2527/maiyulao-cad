import { useMutation } from '@tanstack/react-query'
import type { Box, Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import { api, errorText } from '../../../lib/api'
import { boxAround, boxSize, contains } from '../../../lib/box'
import type { Focus } from './focus'
import { touches } from './hitTest'

type Options = {
  docId: string
  sheet: string | undefined
  hidden: ReadonlySet<string>
  onFocus: (focus: Focus | null) => void
  notify: (message: string, bad?: boolean) => void
}

/** Asks the CLI what is under the pointer or inside a box, and selects it. */
export function usePicking({ docId, sheet, hidden, onFocus, notify }: Options) {
  const { t } = useI18n()
  const onError = (error: Error) => notify(errorText(error, t), true)

  const point = useMutation({
    mutationFn: ({ at, reach }: { at: Point; reach: number }) => api.at(docId, sheet!, boxAround(at, reach)),
    onSuccess: ({ entities, units }, { at, reach }) => {
      const area = boxAround(at, reach)
      // Many objects can overlap at one point. The smallest one is what the person aimed at.
      const [entity] = entities
        .filter((e) => !hidden.has(e.layer) && touches(area, e))
        .sort((a, b) => boxSize(a.bbox) - boxSize(b.bbox))
      onFocus(entity ? { kind: 'entities', entities: [entity], units } : null)
    },
    onError,
  })

  // Like AutoCAD: dragging right takes objects fully inside, dragging left also takes the ones it touches.
  const area = useMutation({
    mutationFn: ({ box }: { box: Box; crossing: boolean }) => api.inside(docId, sheet!, box),
    onSuccess: ({ entities, units, truncated, returned }, { box, crossing }) => {
      const taken = entities.filter((e) => !hidden.has(e.layer) && (crossing ? touches(box, e) : contains(box, e.bbox)))
      onFocus(taken.length > 0 ? { kind: 'entities', entities: taken, units } : null)
      if (truncated) notify(t.selection.truncated(returned))
    },
    onError,
  })

  return {
    pickPoint: (at: Point, reach: number) => point.mutate({ at, reach }),
    pickArea: (box: Box, crossing: boolean) => area.mutate({ box, crossing }),
  }
}
