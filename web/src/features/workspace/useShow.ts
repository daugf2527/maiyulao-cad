import { useEffect, useEffectEvent, useLayoutEffect, useRef, useState, type RefObject } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import type { Shown } from '../../../shared/chat.ts'
import { boxOfAll } from '../../../shared/box.ts'
import type { Box } from '../../../shared/types.ts'
import { useI18n } from '../../i18n/useI18n.ts'
import { api, errorText } from '../../lib/api.ts'
import { queries } from '../../lib/queries.ts'
import type { Notify } from '../../lib/types.ts'
import type { Focus } from '../viewer/selection/focus.ts'

type Options = {
  docId: string
  layout: string
  /** The picture of this sheet is there. */
  ready: boolean
  /** This version belongs to the history of the drawing on screen. In any other one, a handle can be another object. */
  isKnown: (docId: string) => boolean
  /** The person looks at another version, or a change is on its way. */
  isOther: boolean
  /** The person is in the middle of something, such as a command, that must not be disturbed. */
  isBusy: () => boolean
  /** A command is running. It keeps its own selection. */
  isWorking: boolean
  focus: Focus | null
  hidden: ReadonlySet<string>
  viewer: RefObject<{ focus: (box: Box) => void; follow: (box: Box) => void; moves: () => number } | null>
  onFocus: (focus: Focus | null) => void
  onSheet: (layout: string) => void
  onLayer: (layer: string) => void
  notify: Notify
}

/** The page reads objects again after a change, so the same selection can be a new list. */
function isSameFocus(a: Focus | null, b: Focus | null) {
  if (a?.kind !== 'entities' || b?.kind !== 'entities' || a === b) return a === b
  return a.entities.length === b.entities.length && a.entities.every(({ handle_hex }, i) => handle_hex === b.entities[i]!.handle_hex)
}
const same = (a: Box, b: Box) => a.every((value, i) => value === b[i])

/** What the person is in the middle of. The AI must not disturb any of it. */
export const isInUse = ({ isWorking, typed, isDragging, card }: { isWorking: boolean; typed: string; isDragging: boolean; card: HTMLElement | null }) =>
  isWorking || typed !== '' || isDragging
  // Words in a card would be lost, and an open menu would change the objects of the AI.
  || card?.contains(document.activeElement) === true || document.querySelector('[aria-expanded=true]:is([aria-haspopup], [role=combobox])') !== null

/**
 * Goes to what the AI points at. The view follows the AI until the person moves it or selects something. From then on it
 * is theirs for the rest of that answer, and a click on the line in the chat still goes there.
 */
export function useShow(options: Options) {
  const { t } = useI18n()
  const client = useQueryClient()
  /** The newest, for what comes after a wait. Two places can come before the page is drawn again, so `point` writes here too. */
  const now = useRef(options)
  /** Only the last one counts. */
  const round = useRef(0)
  /** How the page was when the answer began, and after each of its places. When it is not like that any more, the person took over. */
  const led = useRef<{ turn: string; moves: number; focus: Focus | null } | null>(null)
  useLayoutEffect(() => {
    // Every sheet counts its moves from the start, so only this tells that the person went to another one and back.
    if (now.current.layout !== options.layout) led.current = null
    now.current = options
  })
  /** A place on another sheet, until that sheet is there. */
  const wanted = useRef<Shown | null>(null)
  const [pointed, setPointed] = useState<Focus | null>(null)

  /** A sheet that is not there yet starts without any. */
  const movesNow = () => now.current.viewer.current?.moves() ?? 0
  const lead = (turn: string) => {
    led.current = { turn, moves: movesNow(), focus: now.current.focus }
  }
  const mayLead = (turn: string) => {
    const { isOther, isBusy, focus } = now.current
    const last = led.current
    if (last?.turn !== turn) return false
    if (last.moves !== movesNow() || !isSameFocus(last.focus, focus)) {
      led.current = null
      return false
    }
    return !isOther && !isBusy()
  }

  /** What is there now. An older version is never used: the objects are looked up again, and a room must be the same. */
  const find = async (shown: Shown): Promise<{ focus: Focus; box: Box; lost?: number } | null> => {
    const { docId, layout, isKnown } = now.current
    const { handles, room: id, box } = shown
    if (id !== undefined) {
      const { rooms } = await client.ensureQueryData(queries.rooms(docId, layout))
      const room = rooms.find((one) => one.id === id && same(one.bbox, box)) ?? rooms.find((one) => same(one.bbox, box))
      return room ? { focus: { kind: 'room', room }, box } : null
    }
    if (handles.length === 0) return { focus: { kind: 'area', box }, box }
    if (!isKnown(shown.docId)) return null
    const { entities, units } = await api.objects(docId, layout, handles)
    if (entities.length === 0) return null
    return {
      focus: { kind: 'entities', entities, units }, lost: handles.length - entities.length,
      box: shown.docId === docId ? box : boxOfAll(entities.map((entity) => entity.bbox)),
    }
  }

  const point = (focus: Focus, layer?: string) => {
    now.current.onFocus(focus)
    now.current = { ...now.current, focus }
    setPointed(focus)
    const { hidden, onLayer, notify } = now.current
    // An object that nobody can see must not be selected: the next Delete would take it too.
    const unseen = focus.kind === 'entities' ? focus.entities.filter(({ parts }) => parts.every((part) => hidden.has(part.layer))) : []
    const layers = layer !== undefined ? [layer] : unseen.flatMap(({ parts }) => parts.map((part) => part.layer))
    const off = [...new Set(layers)].filter((one) => hidden.has(one))
    off.forEach(onLayer)
    if (off.length > 0) notify(t.ask.layersOn(off.length))
  }

  const go = async (shown: Shown, turn?: string): Promise<void> => {
    const { docId, layout } = now.current
    const mine = ++round.current
    const found = await find(shown).catch((error: unknown) => {
      if (mine === round.current && !turn) now.current.notify(errorText(error, t), { bad: true })
    })
    if (found === undefined || mine !== round.current || now.current.layout !== layout) return
    // The drawing was changed while the answer was on its way.
    if (now.current.docId !== docId) return turn ? undefined : go(shown)
    if (turn && !mayLead(turn)) return
    if (!found) {
      if (!turn) now.current.notify(t.ask.showGone, { bad: true })
      return
    }
    const { focus, box, lost = 0 } = found
    if (!now.current.isWorking) point(focus, shown.layer)
    if (turn) {
      now.current.viewer.current?.follow(box)
      lead(turn)
    } else {
      now.current.viewer.current?.focus(box)
      if (lost > 0) now.current.notify(t.ask.showPartly(lost))
    }
  }

  const arrive = useEffectEvent((layout: string) => {
    const next = wanted.current
    wanted.current = null
    // The person may have gone to yet another sheet.
    if (next?.layout === layout) void go(next)
  })
  const { layout, ready } = options
  useEffect(() => {
    if (ready) arrive(layout)
  }, [layout, ready])

  return {
    /** What is selected is from an answer, and not the choice of the person. */
    isPointed: options.focus !== null && isSameFocus(options.focus, pointed),
    /** The two sides of Compare are different files. A lookup from one must never land on the other. */
    forget: () => {
      round.current++
      wanted.current = null
      led.current = null
      // point() can have set the focus before React has rendered the highlight.
      const { focus, onFocus } = now.current
      if (focus?.kind === 'area' || focus?.kind === 'room') onFocus(null)
      setPointed(null)
    },
    /** An answer begins. What the person does from now on counts. */
    start: lead,
    /** The AI points at it. Does nothing when that would disturb the person, or when the drawing is another one by now. */
    follow: (shown: Shown, turn: string) => {
      const { docId, layout } = now.current
      if (shown.docId === docId && shown.layout === layout && mayLead(turn)) void go(shown, turn)
    },
    /** The person asks for it. */
    goTo: (shown: Shown) => {
      led.current = null
      const { layout, ready, onSheet } = now.current
      if (shown.layout === layout && ready) return void go(shown)
      // Whatever is still looked up for the sheet before.
      round.current += 1
      wanted.current = shown
      if (shown.layout !== layout) onSheet(shown.layout)
    },
  }
}
