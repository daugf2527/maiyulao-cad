import { useQuery, useQueryClient } from '@tanstack/react-query'
import type { AiSettings, SettingsChange } from '../../../shared/chat.ts'
import { api } from '../../lib/api.ts'
import { queries } from '../../lib/queries.ts'

const NONE: AiSettings = { agreed: [], search: false }

function withChange(now: AiSettings, { agree, effort, ...change }: SettingsChange): AiSettings {
  return { ...now, ...change, ...(effort !== undefined && { effort: effort ?? undefined }), ...(agree && { agreed: [...now.agreed, agree] }) }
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
