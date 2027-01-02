import type { AiModel } from '../../../shared/chat.ts'

export type RawAgyModel = { modelId: string; name: string }

const EFFORT_ORDER = ['low', 'medium', 'high', 'xhigh', 'max'] as const
const EFFORT_SUFFIX = /-(low|medium|high|xhigh|max)$/
const LABEL_EFFORT = /\s*\((?:Low|Medium|High|XHigh|Extra|Max)\)\s*$/i

const rank = (effort: string) => {
  const index = EFFORT_ORDER.indexOf(effort as (typeof EFFORT_ORDER)[number])
  return index === -1 ? EFFORT_ORDER.length : index
}

/**
 * Groups `agy` model IDs that differ only by effort suffix (e.g. `gemini-4-neon-high`, `gemini-4-neon-low`)
 * into one `AiModel` entry with sorted effort levels so the model + effort picker matches Claude Code.
 */
export function groupAgyModels(raw: RawAgyModel[], currentModelId?: string): { models: AiModel[]; model?: string } {
  const byBase = new Map<string, { name: string; efforts: Set<string>; exact: boolean }>()
  for (const { modelId, name } of raw) {
    if (!modelId || !name) continue
    const match = EFFORT_SUFFIX.exec(modelId)
    const baseId = match ? modelId.slice(0, match.index) : modelId
    const baseName = match ? name.replace(LABEL_EFFORT, '').trim() : name.trim()
    const entry = byBase.get(baseId) ?? { name: baseName || baseId, efforts: new Set<string>(), exact: false }
    if (match) entry.efforts.add(match[1]!)
    else entry.exact = true
    byBase.set(baseId, entry)
  }
  const models: AiModel[] = [...byBase.entries()].map(([id, { name, efforts }]) => ({
    id,
    name,
    efforts: [...efforts].sort((a, b) => rank(a) - rank(b)),
    isOlder: false,
  }))
  const currentBase = currentModelId ? currentModelId.replace(EFFORT_SUFFIX, '') : undefined
  const model = models.find(({ id }) => id === currentBase)?.id ?? models[0]?.id
  return { models, ...(model && { model }) }
}

/**
 * The values to give `agy` as its `model`, in order. Only the exact model counts, alone or with a known effort ending.
 * Without an effort, `agy` chooses: a session that has the model keeps its variant, and else `agy` gets the model without
 * an ending. `current` is what the session has, and `own` what a new one starts with. A copy of an earlier session still
 * has what was chosen then, so it gets `own` back first.
 */
export function agyModelChoice(model: string | undefined, effort: string | undefined, available: RawAgyModel[], current?: string, own?: string): string[] {
  if (!model) return []
  if (effort) return [available.some(({ modelId }) => modelId === `${model}-${effort}`) ? `${model}-${effort}` : model]
  const back = own && own !== current ? [own] : []
  const now = own ?? current
  return now === model || now?.replace(EFFORT_SUFFIX, '') === model ? back : [...back, model]
}
