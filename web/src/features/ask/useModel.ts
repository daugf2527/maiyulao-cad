import { useState } from 'react'
import type { AiModel, AiStatus } from '../../../shared/chat.ts'

const MODEL = 'maiyulao-ai-model'
const SEARCH = 'maiyulao-ai-search'
const EFFORT = 'maiyulao-ai-effort'

export type ModelChoice = {
  models: AiModel[]
  /** None when the AI program has no list. */
  model?: AiModel
  /** None when the AI program decides. */
  effort?: string
  /** The AI may search the web. Off until the person turns it on. */
  search: boolean
  setSearch: (on: boolean) => void
  setModel: (id: string) => void
  setEffort: (effort: string | undefined) => void
}

/** Which model answers, how hard it thinks, and whether it may search the web. The browser remembers it. A choice that is no longer there does not count. */
export function useModel({ models = [], model: usual }: AiStatus): ModelChoice {
  const [savedModel, setModel] = useState(() => localStorage.getItem(MODEL))
  const [savedEffort, setEffort] = useState(() => localStorage.getItem(EFFORT) ?? undefined)
  const [search, setSearch] = useState(() => localStorage.getItem(SEARCH) === 'on')
  const model = models.find(({ id }) => id === savedModel) ?? models.find(({ id }) => id === usual)
  return {
    models,
    model,
    effort: model?.efforts.find((effort) => effort === savedEffort),
    search,
    setSearch: (on) => {
      localStorage.setItem(SEARCH, on ? 'on' : 'off')
      setSearch(on)
    },
    setModel: (id) => {
      localStorage.setItem(MODEL, id)
      setModel(id)
    },
    setEffort: (effort) => {
      if (effort) localStorage.setItem(EFFORT, effort)
      else localStorage.removeItem(EFFORT)
      setEffort(effort)
    },
  }
}
