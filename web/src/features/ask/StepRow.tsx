import { memo } from 'react'
import { GlobeIcon, HashIcon, ListChecksIcon, LocateFixedIcon, RulerIcon, ScanEyeIcon, ScanSearchIcon, TextSearchIcon, TriangleAlertIcon, type LucideIcon } from 'lucide-react'
import type { Shown, Step } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { tip } from '../../ui/tip'
import type { Part } from './messages'

const KINDS: Record<NonNullable<Step['kind']>, LucideIcon> = { count: HashIcon, measure: RulerIcon, read: TextSearchIcon, check: ListChecksIcon }
const TOOLS: Record<Step['tool'], LucideIcon> = { look: ScanEyeIcon, ask: ScanSearchIcon, show: LocateFixedIcon, search: GlobeIcon }

type Props = Omit<Extract<Part, { type: 'step' }>, 'type'> & { running: boolean; onShow: (shown: Shown) => void }

/** One thing that the AI did, between its words. A place in the drawing can be clicked, to go there again. */
export const StepRow = memo(({ step, state, shown, running, onShow }: Props) => {
  const { ask, takeoff } = useI18n().t
  const failed = state === 'failed'
  const Icon = failed ? TriangleAlertIcon : step.kind ? KINDS[step.kind] : TOOLS[step.tool]
  const details = [
    failed && ask.stepFailed,
    shown?.room !== undefined && takeoff.roomNumber(shown.room),
    shown?.count !== undefined && ask.shownObjects(shown.count),
    shown?.missing !== undefined && ask.shownMissing(shown.missing),
  ].filter(Boolean)
  const content = (
    <>
      <Icon className={`size-3.5 shrink-0 ${running || shown ? 'text-accent-ink' : ''}`} aria-hidden="true" />
      <span className="min-w-0 break-words">{[step.title ?? ask.steps[step.tool], ...details].join(' · ')}</span>
    </>
  )
  // As high as the button that it becomes, so nothing jumps.
  const height = step.tool === 'show' ? 'min-h-(--row)' : ''
  if (shown) {
    return (
      <button type="button" {...tip(ask.goThere)} className="row -mx-2 w-auto max-w-[calc(100%+1rem)] self-start px-2 py-1 text-xs text-body" onClick={() => onShow(shown)}>
        {content}
      </button>
    )
  }
  return (
    <p role={running ? 'status' : undefined} className={`flex items-center gap-2 text-xs text-muted ${height} ${running ? 'animate-pulse motion-reduce:animate-none' : ''}`}>
      {content}
    </p>
  )
})
