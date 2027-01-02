import type { ProgramId } from '../../../shared/chat.ts'
import type { AddAction, Shape } from '../../../shared/types.ts'
import type { DraftNews, LiveStep } from '../../lib/types.ts'

/**
 * What the AI draws for the last question. `drawing` is until its answer is over, and then the person decides. After Keep
 * it is `kept`, until the picture of the new version is on the page.
 */
export type Live = {
  chat: string
  /** The version of the drawing that it is for. */
  docId: string
  phase: 'drawing' | 'ready' | 'keeping' | 'kept'
  /** The AI program that draws it. */
  program?: ProgramId
  /** What the AI draws now, in its own words. */
  title?: string
  /** The page shows all of it at once, without the pen. The person ended the answer, or pressed Keep before the pen was done. */
  isStopped?: true
  /** The helper gives it with the first step. */
  id?: string
  steps: LiveStep[]
  /** The version with the draft in it. */
  keptAs?: string
}

export const drawnOf = ({ steps }: Live) => steps.filter(({ isRefused }) => !isRefused)
export const refusedOf = (live: Live) => live.steps.length - drawnOf(live).length

/** The draft after something that the helper told. Steps that did not change stay the same objects, so the page draws only the new ones. */
export function withNews(live: Live | null, news: DraftNews): Live | null {
  if (news.type === 'gone') return null
  if (news.type === 'over') {
    if (live?.phase !== 'drawing') return live
    return live.id !== undefined && drawnOf(live).length > 0 ? { ...live, phase: 'ready', ...(news.isStopped && { isStopped: true as const }) } : null
  }
  const { chat, docId } = news
  const now: Live = live?.phase === 'drawing' ? live : { chat, docId, phase: 'drawing', steps: [] }
  if (news.type === 'begin') return { ...now, title: news.title, ...(news.program && { program: news.program }) }
  const { event } = news
  if (event.type === 'draw') return { ...now, id: event.draft, steps: [...now.steps, ...event.steps] }
  const gone = new Set(event.steps)
  // The AI wrote something else in the end, so these were never meant. Others were refused, and the person sees which.
  if (!event.problem) return { ...now, steps: now.steps.filter(({ n }) => !gone.has(n)) }
  return { ...now, steps: now.steps.map((step) => (gone.has(step.n) ? { ...step, isRefused: true } : step)) }
}

function groupBy<K>(steps: LiveStep[], keyOf: (step: LiveStep) => K): [K, LiveStep[]][] {
  const groups = new Map<K, LiveStep[]>()
  for (const step of steps) groups.set(keyOf(step), [...(groups.get(keyOf(step)) ?? []), step])
  return [...groups]
}

/** The same objects as the page's own changes, one for each layer. */
export function actionsOf(steps: LiveStep[]): AddAction[] {
  return groupBy(steps, ({ layer }) => layer).map(([layer, on]) => ({ op: 'add', layer, shapes: on.map(({ shape }) => shape) }))
}

/** How many of each kind, the most first. */
export function kindsOf(steps: LiveStep[]): { kind: Shape['type']; n: number }[] {
  return groupBy(steps, ({ shape }) => shape.type).map(([kind, all]) => ({ kind, n: all.length })).sort((a, b) => b.n - a.n)
}
