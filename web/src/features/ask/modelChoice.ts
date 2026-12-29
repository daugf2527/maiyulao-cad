import type { AiModel, AiSettings, AiStatus, SettingsChange } from '../../../shared/chat.ts'

export type ModelChoice = {
  models: AiModel[]
  /** None when the AI program has no list. */
  model?: AiModel
  /** None when the AI program decides. */
  effort?: string
  /** The AI may search the web. Off until the person turns it on. */
  search: boolean
  change: (change: SettingsChange) => void
}

/** Which model answers, how hard it thinks, and whether it may search the web. A choice that is no longer there does not count. */
export function modelChoice({ models = [], model: usual }: AiStatus, settings: AiSettings, change: ModelChoice['change']): ModelChoice {
  const model = models.find(({ id }) => id === settings.model) ?? models.find(({ id }) => id === usual)
  return { models, model, effort: model?.efforts.find((effort) => effort === settings.effort), search: settings.search, change }
}
