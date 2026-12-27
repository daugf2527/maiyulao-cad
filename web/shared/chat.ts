/** What the page and the helper tell each other about the chat with an AI. */

export const MAX_QUESTION = 8000
/** As many as the page can select at once. */
export const MAX_SELECTED = 100_000

/** The tools of the AI. It has no others. */
export type AiTool = 'look' | 'ask'

/** What a script is for, which is only for the icon in the chat. */
export const STEP_KINDS = ['count', 'measure', 'read', 'check'] as const

/** One use of a tool, or one search on the web. `title` is in the words of the AI, so it is only ever shown as text. */
export type Step = { id: number; tool: AiTool | 'search'; kind?: (typeof STEP_KINDS)[number]; title?: string }

export type AiModel = {
  id: string
  name: string
  /** How hard it can think, from little to much. Empty when it has no such choice. */
  efforts: string[]
  /** A newer one of the same kind is in the list too. */
  isOlder: boolean
}

export const ANTHROPIC = 'Anthropic'

export type AiStatus = {
  state: 'ready' | 'missing' | 'signed-out'
  /** Where the AI runs when the person's own settings send it to another service, such as a company's gateway. */
  runsOn?: string
  /** What the person can choose from, as the AI program itself tells. Without a list there is no choice. */
  models?: AiModel[]
  /** The one to use when the person has not chosen. */
  model?: string
}

export type Question = {
  /** Made by the page, one for each chat. */
  chat: string
  /** The service the person agreed to use for this question. */
  service: string
  question: string
  layout: string
  /** Handles of the selected objects. */
  selected: string[]
  /** Names from `AiStatus.models`. Without them, the AI program decides. */
  model?: string
  effort?: string
  /** The person allows the AI to search the web for this answer. */
  search?: boolean
}

/** The answer comes as lines, each with one of these. The last one is always `end`. */
export type ChatEvent =
  | { type: 'text'; text: string }
  | { type: 'step'; step: Step }
  | { type: 'step-end'; id: number; failed: boolean }
  | { type: 'end'; problem?: ChatProblem }

/** `code` has its words in the page's languages. `message` is the English one. `resetsAt` is in milliseconds. */
export type ChatProblem = { code: string; message: string; resetsAt?: number }
