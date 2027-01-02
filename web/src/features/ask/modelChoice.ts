import { ANTHROPIC, ANTIGRAVITY, CAN, type AiModel, type AiSettings, type AiStatus, type ProgramId, type ProgramStatus, type SettingsChange } from '../../../shared/chat.ts'

export type ModelChoice = {
  models: AiModel[]
  /** None when the AI program has no list. */
  model?: AiModel
  /** None when the AI program decides. */
  effort?: string
  /** The AI may search the web. Off until the person turns it on. */
  search: boolean
  /** The AI program can search only after the person said yes to each search. */
  canSearch: boolean
  change: (change: SettingsChange) => void
}

const FALLBACK_META: Record<ProgramId, { name: string; service: string }> = {
  claude: { name: 'Claude Code', service: ANTHROPIC },
  agy: { name: 'Antigravity', service: ANTIGRAVITY },
}

/** Resolves the active program's status from multi-harness `AiStatus` (or standalone single-program `AiStatus`). */
export function activeProgramStatus(status: AiStatus | undefined, preferred?: ProgramId): ProgramStatus {
  const list = status?.programs
  if (list && list.length > 0) {
    const id = preferred ?? status.program
    return (id ? list.find((one) => one.id === id) : undefined) ?? list.find(({ state }) => state === 'ready') ?? list[0]!
  }
  const id: ProgramId = preferred ?? status?.program ?? 'claude'
  const meta = FALLBACK_META[id]
  return {
    id,
    name: meta.name,
    service: meta.service,
    state: status?.state ?? 'missing',
    ...(status?.pays && { pays: status.pays }),
    ...(status?.runsOn && { runsOn: status.runsOn }),
    ...(status?.models && { models: status.models }),
    ...(status?.model && { model: status.model }),
  }
}

/** One that the person could go to instead. One that was not asked yet may well be ready. */
export const otherProgram = (programs: ProgramStatus[] | undefined, active: ProgramStatus) =>
  active.state === 'ready' ? undefined : programs?.find(({ id, state }) => id !== active.id && (state === 'ready' || state === 'unchecked'))

/** Which model answers, how hard it thinks, and whether it may search the web. A choice that is no longer there does not count. */
export function modelChoice(
  status: Pick<AiStatus, 'models' | 'model'>,
  settings: AiSettings,
  change: ModelChoice['change'],
  program?: ProgramId,
): ModelChoice {
  const { models = [], model: usual } = status
  const saved = program && settings.choices?.[program] ? settings.choices[program] : settings
  const model = models.find(({ id }) => id === saved.model) ?? models.find(({ id }) => id === usual)
  const canSearch = CAN[program ?? 'claude'].search
  // With its program, because another window may have chosen another one since.
  const save: ModelChoice['change'] = (next) => change(program && (next.model !== undefined || next.effort !== undefined) ? { program, ...next } : next)
  return { models, model, effort: model?.efforts.find((effort) => effort === saved.effort), search: canSearch && settings.search, canSearch, change: save }
}
