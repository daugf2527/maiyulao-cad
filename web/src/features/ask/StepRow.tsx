import { memo } from 'react'
import { BanIcon, GlobeIcon, HashIcon, ListChecksIcon, RulerIcon, ScanEyeIcon, ScanSearchIcon, TextSearchIcon, TriangleAlertIcon, type LucideIcon } from 'lucide-react'
import type { Step } from '../../../shared/chat'
import type { Part } from './useChat'
import { useI18n } from '../../i18n/useI18n'

const KINDS: Record<NonNullable<Step['kind']>, LucideIcon> = { count: HashIcon, measure: RulerIcon, read: TextSearchIcon, check: ListChecksIcon }
const TOOLS: Record<Step['tool'], LucideIcon> = { look: ScanEyeIcon, ask: ScanSearchIcon, search: GlobeIcon }

/** One thing that the AI did, between its words. */
export const StepRow = memo(({ step, state, running }: { step: Step; state: Extract<Part, { type: 'step' }>['state']; running: boolean }) => {
  const { ask } = useI18n().t
  const failed = state === 'failed'
  const Icon = failed ? TriangleAlertIcon : state === 'refused' ? BanIcon : step.kind ? KINDS[step.kind] : TOOLS[step.tool]
  return (
    <p role={running ? 'status' : undefined} className={`flex items-center gap-2 text-xs text-muted ${running ? 'animate-pulse motion-reduce:animate-none' : ''}`}>
      <Icon className={`size-3.5 shrink-0 ${running ? 'text-accent-ink' : ''}`} aria-hidden="true" />
      <span className="min-w-0 break-words">{step.title ?? ask.steps[step.tool]}{failed && ` · ${ask.stepFailed}`}{state === 'refused' && ` · ${ask.refused}`}</span>
    </p>
  )
})
