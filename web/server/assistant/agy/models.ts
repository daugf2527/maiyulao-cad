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

const ANSI_ESCAPE = new RegExp(`${String.fromCharCode(27)}\\[[0-9;]*[A-Za-z]`, 'g')

/** Parses `agy models` plain-text lines (`<id>   <Display Name>`). */
export function parseAgyModelsOutput(output: string): RawAgyModel[] {
  const clean = output.replace(ANSI_ESCAPE, '')
  const found: RawAgyModel[] = []
  for (const line of clean.split(/\r?\n/)) {
    const trimmed = line.slice(line.lastIndexOf('\r') + 1).trim()
    if (!trimmed || trimmed.startsWith('Fetching')) continue
    const match = /^([a-z0-9][a-z0-9._-]+)\s{2,}(.+)$/.exec(trimmed)
    if (match) found.push({ modelId: match[1]!, name: match[2]!.trim() })
  }
  return found
}

/** Resolves a grouped `(model, effort)` choice to a concrete `agy` model ID when `availableModels` lists variants. */
export function resolveAgyModelId(model: string | undefined, effort: string | undefined, available: RawAgyModel[]): string | undefined {
  if (!model) return undefined
  const ids = new Set(available.map(({ modelId }) => modelId))
  if (effort && ids.has(`${model}-${effort}`)) return `${model}-${effort}`
  if (ids.has(model)) return model
  return available.find(({ modelId }) => modelId.startsWith(`${model}-`))?.modelId ?? model
}
