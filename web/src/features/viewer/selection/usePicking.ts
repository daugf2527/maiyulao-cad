import { useRef, useState, type Dispatch, type SetStateAction } from 'react'
import type { Box, Entity, Point } from '../../../../shared/types.ts'
import { boxAround, boxSize } from '../../../../shared/box.ts'
import { useI18n } from '../../../i18n/useI18n.ts'
import { api, errorText } from '../../../lib/api.ts'
import type { Notify, Picked, PickStatus } from '../../../lib/types.ts'
import type { Press } from '../canvas/useGestures.ts'
import { select, type Focus, type Take } from './focus.ts'
import { isInside, touches } from './hitTest.ts'

type Options = {
  docId: string
  sheet: string
  hidden: ReadonlySet<string>
  onFocus: Dispatch<SetStateAction<Focus | null>>
  notify: Notify
}

/** Selects as AutoCAD does: every click and box adds to the selection, and with Shift it takes away. */
export function usePicking({ docId, sheet, hidden, onFocus, notify }: Options) {
  const { t } = useI18n()
  /** Goes up when the picks so far no longer count, so an answer that comes later selects nothing. */
  const round = useRef(0)
  const [picks, setPicks] = useState({ count: 0, failed: false })

  const ask = async (question: Promise<Picked>, choose: (entities: Entity[]) => Entity[], take: Take) => {
    const asked = round.current
    setPicks(({ count, failed }) => ({ count: count + 1, failed: count > 0 && failed }))
    let missed = false
    try {
      const { entities, units, truncated } = await question
      if (asked !== round.current) return true
      const chosen = choose(entities)
      // A click on an empty place keeps the selection, as in AutoCAD. A tap has no Esc key, so it clears it.
      if (chosen.length > 0 || take === 'toggle') onFocus((focus) => (chosen.length > 0 ? select(focus, chosen, units, take) : null))
      missed = truncated
      if (truncated) notify(t.selection.truncated(entities.length))
      return chosen.length > 0
    } catch (error) {
      if (asked !== round.current) return true
      missed = true
      notify(errorText(error, t), { bad: true })
      return true
    } finally {
      if (asked === round.current) setPicks(({ count, failed }) => ({ count: count - 1, failed: failed || missed }))
    }
  }

  const status: PickStatus = picks.count > 0 ? 'pending' : picks.failed ? 'failed' : 'ready'
  return {
    status,
    /** Forgets every click and box that is still being looked up. */
    forget: () => {
      round.current += 1
      setPicks((last) => last.count || last.failed ? { count: 0, failed: false } : last)
    },
    /** Returns false when there is nothing at that place. */
    pickPoint: async (at: Point, reach: number, { touch, shift }: Press, exclude?: ReadonlySet<string>) => {
      const area = boxAround(at, reach)
      // Many objects can overlap at one point. The smallest one is what the person aimed at.
      const smallest = (entities: Entity[]) =>
        entities.filter((entity) => !exclude?.has(entity.handle_hex) && touches(area, entity, hidden)).sort((a, b) => boxSize(a.bbox) - boxSize(b.bbox)).slice(0, 1)
      return ask(api.at(docId, sheet, area), smallest, touch ? 'toggle' : shift ? 'remove' : 'add')
    },
    /** Dragging right takes what is fully inside. Dragging left also takes what the box touches. */
    pickArea: (box: Box, crossing: boolean, { shift }: Press) => {
      const fits = crossing ? touches : isInside
      void ask(api.inside(docId, sheet, box, !crossing), (all) => all.filter((entity) => fits(box, entity, hidden)), shift ? 'remove' : 'add')
    },
    pickAll: (box: Box) =>
      void ask(api.inside(docId, sheet, box), (all) => all.filter((entity) => touches(box, entity, hidden)), 'replace'),
    /** Returns false when none of them are there any more. */
    pickHandles: (handles: string[]) => ask(api.objects(docId, sheet, handles), (all) => all, 'replace'),
    /** Reads selected objects again, after a change gave them another size. */
    refresh: async (handles: string[]) => {
      const { entities } = await api.objects(docId, sheet, handles)
      const fresh = new Map(entities.map((entity) => [entity.handle_hex, entity]))
      onFocus((focus) =>
        focus?.kind === 'entities' ? { ...focus, entities: focus.entities.map((entity) => fresh.get(entity.handle_hex) ?? entity) } : focus,
      )
    },
  }
}
