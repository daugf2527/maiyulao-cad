import { useQuery, useQueryClient } from '@tanstack/react-query'
import type { AiSettings, ProgramChoice, ProgramId, SettingsChange } from '../../../shared/chat.ts'
import { api } from '../../lib/api.ts'
import { queries } from '../../lib/queries.ts'

const NONE: AiSettings = { agreed: [], search: false }

function withChange(now: AiSettings, { agree, effort, program, ...change }: SettingsChange): AiSettings {
  const switched = program !== undefined && program !== now.program
  const active = program ?? now.program
  const prev: ProgramId = now.program ?? 'claude'
  const choices: Partial<Record<ProgramId, ProgramChoice>> = { ...(now.choices ?? {}) }
  if (switched && !choices[prev] && (now.model || now.effort)) {
    choices[prev] = { ...(now.model && { model: now.model }), ...(now.effort && { effort: now.effort }) }
  }
  const saved = switched ? choices[program!] : undefined
  const model = change.model !== undefined ? change.model : switched ? saved?.model : now.model
  const nextEffort = effort === null ? undefined : effort !== undefined ? effort : switched ? saved?.effort : now.effort
  if (active) {
    const entry: ProgramChoice = { ...(model && { model }), ...(nextEffort && { effort: nextEffort }) }
    if (entry.model || entry.effort) choices[active] = entry
    else delete choices[active]
  }
  const hasChoices = Object.keys(choices).length > 0
  return {
    ...now,
    ...change,
    ...(active && { program: active }),
    ...(switched || change.model !== undefined ? { model } : {}),
    ...(switched || effort !== undefined ? { effort: nextEffort } : {}),
    ...(hasChoices && { choices }),
    ...(agree && { agreed: [...now.agreed, agree] }),
  }
}

/** What the person chose for the AI. A choice counts at once, also when it could not be saved for the next time. */
export function useSettings(onProblem: (error: unknown) => void) {
  const client = useQueryClient()
  const { queryKey } = queries.aiSettings()
  const { data: settings = NONE, isPending } = useQuery(queries.aiSettings())
  const change = async (next: SettingsChange) => {
    // The first answer may still be on its way, and would undo this.
    await client.ensureQueryData(queries.aiSettings()).catch(() => {})
    client.setQueryData<AiSettings>(queryKey, (now = NONE) => withChange(now, next))
    api.changeSettings(next).catch(onProblem)
  }
  return { settings, isPending, change: (next: SettingsChange) => void change(next) }
}
