import type { MouseEvent } from 'react'
import { LoaderCircleIcon, LocateFixedIcon, PencilRulerIcon, SquareIcon } from 'lucide-react'
import type { Messages } from '../../i18n/en'
import { forProgram } from '../../i18n/forProgram'
import { useI18n } from '../../i18n/useI18n'
import { IconButton } from '../../ui/Buttons'
import { fluidWidth } from '../../ui/fluidSize'
import { useChatNow } from '../ask/switching'
import { drawnOf, kindsOf, refusedOf, type Live } from './live'

type Props = {
  live: Live | null
  /** What the AI does before it draws anything, or instead of it. */
  doing: string | null
  /** The drawing changed since, so it cannot be kept now. */
  isOld: boolean
  /** The next Escape throws it away. */
  armed: boolean
  onStop: () => void
  /** False when the person has to look at the draft first, and the button stays. */
  onKeep: () => boolean
  onUndo: () => void
  onShow: () => void
  /** The button that was pressed with the keyboard goes away. */
  onLeave: () => void
}

const KEEP_KEY = '↵'
const KINDS = { polyline: 'LWPOLYLINE', line: 'LINE', circle: 'CIRCLE', arc: 'ARC', ellipse: 'ELLIPSE', text: 'TEXT', mtext: 'MTEXT', dimension: 'DIMENSION', leader: 'LEADER', hatch: 'HATCH' }

const hintOf = ({ live, isOld, armed }: Pick<Props, 'isOld' | 'armed'> & { live: Live }, t: Messages) =>
  live.phase !== 'ready' ? null : isOld ? t.live.old : armed ? t.live.escapeAgain : null

/** For a screen reader. Always on the page, because one that comes with its words in it is often not read. Not each step, or it would never be done. */
export function LiveStatus({ live, ...state }: Pick<Props, 'isOld' | 'armed'> & { live: Live | null }) {
  const { fmt, ...i18n } = useI18n()
  const t = forProgram(i18n.t, live?.program)
  const say = (live: Live) => {
    const drawn = drawnOf(live)
    const refused = refusedOf(live)
    if (live.phase === 'drawing') return t.live.drawing(live.title)
    if (live.phase === 'keeping') return t.live.keeping
    if (live.phase === 'kept') return t.live.kept(drawn.length)
    const list = kindsOf(drawn).map(({ kind, n }) => `${fmt.entityName(KINDS[kind])}: ${n}`).join(', ')
    return [t.live.ready(list), refused > 0 && t.live.refused(refused), hintOf({ live, ...state }, t)].filter(Boolean).join(' ')
  }
  return <p role="status" className="sr-only">{live && say(live)}</p>
}

/** What the AI draws, with what the person can do about it. */
export function LiveBar({ live, doing, isOld, armed, onStop, onKeep, onUndo, onShow, onLeave }: Props) {
  const chat = useChatNow()
  const t = forProgram(useI18n().t, live?.program ?? chat.program)
  const drawn = live ? drawnOf(live) : []
  const refused = live ? refusedOf(live) : 0
  const isAtWork = live === null || live.phase === 'drawing'
  const isReady = live?.phase === 'ready'
  const title = live ? (live.title ?? t.live.label) : doing
  /** The mouse never takes the keyboard here, so a button that has it was pressed with a key. */
  const press = (act: () => void | boolean) => ({ currentTarget }: MouseEvent) => {
    const hadKeyboard = document.activeElement === currentTarget
    if (act() !== false && hadKeyboard) onLeave()
  }
  const Icon = isReady ? PencilRulerIcon : LoaderCircleIcon
  const facts = [drawn.length > 0 && t.live.objects(drawn.length), refused > 0 && t.live.refused(refused)].filter(Boolean)
  const hint = live && hintOf({ live, isOld, armed }, t)
  return (
    // The keyboard belongs to the drawing, so a click here must not take it.
    <div ref={fluidWidth} role="group" aria-label={live ? t.live.label : t.live.atWork} className="floating rise flex max-w-full items-center gap-1 rounded-[10px] py-1 pr-1 pl-3 text-xs" onMouseDown={(event) => event.preventDefault()}>
      <Icon className={`size-3.5 shrink-0 text-accent-ink ${isReady ? '' : 'animate-spin motion-reduce:animate-none'}`} aria-hidden="true" />
      <p className="mx-1 min-w-0" aria-hidden="true">
        {hint ? <span className={isOld ? 'text-warn' : 'text-ink'}>{hint}</span> : (
          <span className="flex min-w-0 gap-1.5">
            <span className="min-w-0 truncate font-medium text-ink">{title}</span>
            {facts.length > 0 && <span className="shrink-0 text-muted tabular-nums">{facts.join(' · ')}</span>}
          </span>
        )}
      </p>
      {live && live.steps.length > 0 && <IconButton label={t.live.show} onClick={onShow}><LocateFixedIcon className="size-3.5" /></IconButton>}
      {isAtWork ? (
        <button type="button" className="control outlined px-2.5" onClick={press(onStop)}><SquareIcon className="size-3 fill-current" aria-hidden="true" />{t.live.stop}</button>
      ) : (
        <>
          <button type="button" className="control outlined px-2.5" disabled={!isReady} onClick={press(onUndo)}>{t.live.undo}</button>
          <button type="button" className="primary" disabled={!isReady || isOld} onClick={press(onKeep)}>{t.live.keep}<span className="font-mono pointer-coarse:hidden" aria-hidden="true">{KEEP_KEY}</span></button>
        </>
      )}
    </div>
  )
}
