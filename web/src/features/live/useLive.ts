import { useEffect, useRef, useState } from 'react'
import type { AddAction, Doc } from '../../../shared/types.ts'
import { useI18n } from '../../i18n/useI18n.ts'
import { forProgram } from '../../i18n/forProgram.ts'
import { api, ApiError, errorText } from '../../lib/api.ts'
import type { DraftNews, Notify } from '../../lib/types.ts'
import { actionsOf, drawnOf, withNews, type Live } from './live.ts'

type Options = {
  docId: string
  /** A change of the person is on its way to the CLI. */
  changing: boolean
  /** The picture of the newest version is not there yet. */
  settling: boolean
  /** Makes it the newest version. Returns false when the drawing is not the version `from` any more. */
  adopt: (doc: Doc, from: string, added: AddAction[]) => boolean
  onStop: () => void
  onKept: (layers: string[]) => void
  notify: Notify
}

/** How long the page waits for the second Escape. */
const ESCAPE_MS = 4000
/** A second press this soon after the first Keep is a double click, not a look at the rest. */
const LOOK_MS = 600

/** What the AI draws, until the person keeps it or not. Nothing of it is in the drawing before that. */
export function useLive({ docId, changing, settling, adopt, onStop, onKept, notify }: Options) {
  const { t } = useI18n()
  const [live, setLive] = useState<Live | null>(null)
  /** The same, for what happens before the page is drawn again. */
  const now = useRef<Live | null>(null)
  const write = (next: Live | null) => {
    now.current = next
    setLive(next)
  }
  /** The next Escape throws the draft away. */
  const [armed, setArmed] = useState(false)
  useEffect(() => {
    if (!armed) return
    const timer = setTimeout(() => setArmed(false), ESCAPE_MS)
    return () => clearTimeout(timer)
  }, [armed])

  // The new picture has it now, or the person is at another version already.
  const isDone = live?.phase === 'kept' && (live.keptAs !== docId || !settling)
  useEffect(() => {
    if (isDone && now.current?.phase === 'kept') write(null)
  }, [isDone])
  const shown = isDone ? null : live
  /** The person changed the drawing since. */
  const isOld = shown !== null && shown.phase !== 'kept' && shown.docId !== docId
  const isWaiting = shown?.phase === 'ready'
  const isKeeping = shown?.phase === 'keeping'
  const isOpen = shown !== null && shown.phase !== 'kept'
  useEffect(() => {
    if (!isOpen) return
    const warn = (event: BeforeUnloadEvent) => event.preventDefault()
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [isOpen])

  /** The newest object that the page showed, as the pen takes some seconds. */
  const seen = useRef<{ id: string; last: number } | null>(null)
  /** When the first Keep showed the rest. */
  const lookedAt = useRef(-Infinity)
  const keep = async () => {
    const draft = now.current
    setArmed(false)
    if (draft?.phase !== 'ready' || draft.id === undefined) return
    if (draft.docId !== docId || changing) return notify(t.live.old, { bad: true })
    const last = draft.steps.at(-1)!.n
    // The person decides only about what they saw. So the first Keep shows the rest, and the next one takes it.
    if (seen.current?.id !== draft.id || seen.current.last < last) {
      lookedAt.current = performance.now()
      write({ ...draft, isStopped: true })
      return notify(t.live.lookFirst)
    }
    if (performance.now() - lookedAt.current < LOOK_MS) return
    write({ ...draft, phase: 'keeping' })
    /** A new question or a new chat took its place. */
    const isGone = () => now.current?.id !== draft.id
    try {
      const { doc, steps = [] } = await api.keepDraft(draft.chat, draft.id, { doc: draft.docId, last })
      if (!doc) return
      if (isGone()) return api.forget(doc.id)
      const wanted = drawnOf(draft)
      const kept = wanted.filter(({ n }) => steps.includes(n))
      const actions = actionsOf(kept)
      if (!adopt(doc, draft.docId, actions)) {
        write(null)
        return notify(t.live.old, { bad: true })
      }
      write({ ...draft, steps: kept, phase: 'kept', keptAs: doc.id })
      onKept(actions.map(({ layer }) => layer))
      if (kept.length < wanted.length) notify(t.live.notKept(wanted.length - kept.length), { bad: true })
    } catch (error) {
      if (isGone()) return
      const isLost = error instanceof ApiError && ['DRAFT_GONE', 'DRAFT_EMPTY', 'EDIT_FILE'].includes(error.code)
      write(isLost ? null : { ...draft, phase: 'ready' })
      notify(errorText(error, t), { bad: true })
    }
  }
  const undo = () => {
    const draft = now.current
    setArmed(false)
    if (draft?.phase !== 'ready') return
    write(null)
    // The helper also throws it away by itself, with the next question or at the end of the chat.
    if (draft.id !== undefined) api.dropDraft(draft.chat, draft.id)
  }

  return {
    live: shown,
    isOld,
    armed: armed && isWaiting,
    /** The person can decide now. */
    isWaiting,
    /** A new question or a new chat would throw it away. */
    isUndecided: isWaiting || isKeeping,
    keep: () => void keep(),
    /** The page shows the objects of this draft up to this one. */
    onSeen: (id: string, last: number) => void (seen.current = { id, last }),
    undo,
    /** Something happened to the draft. */
    onNews: (news: DraftNews) => {
      if (news.type === 'gone' || news.type === 'begin') setArmed(false)
      // While Keep is on its way, only the end of the chat still counts.
      if (now.current?.phase !== 'keeping' || news.type === 'gone') write(withNews(now.current, news))
    },
    /** Stops first, and throws the draft away only at the second time. Returns false when there is nothing to stop. */
    escape: () => {
      const phase = now.current?.phase
      if (phase === 'drawing') onStop()
      else if (phase === 'ready' && armed) return undo(), true
      else if (phase !== 'ready') return false
      setArmed(true)
      return true
    },
    /** Why the person cannot change the drawing or leave it now, if so. */
    whyNot: !isOpen ? null : forProgram(t, shown.program).live[shown.phase === 'drawing' ? 'isDrawing' : isKeeping ? 'keeping' : 'decideFirst'],
  }
}
