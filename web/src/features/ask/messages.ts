import { MAX_FILE_BYTES, type ChatEvent, type Drawn, type Question, type Reply, type Request, type Shown, type Step } from '../../../shared/chat.ts'
import type { Mention } from './mentions.ts'
import type { Attached } from './readFile.ts'

/** Keep up to two full questions of attached file payloads in memory for Edit and Try again. */
export const MAX_KEPT_FILE_BYTES = MAX_FILE_BYTES * 2

/** An answer is words, steps and requests to the person, in the order they came. */
export type Part =
  | { type: 'text'; text: string }
  | { type: 'step'; step: Step; state: 'running' | 'done' | 'failed'; shown?: Shown; drawn?: Drawn }
  | { type: 'request'; request: Request; reply?: Reply; /** The AI does not wait for a reply any more. */ ended?: true }

/** What the question is about, at the moment it is sent. */
export type About = { docId: string; layout: string; selected: string[]; /** The objects are what an answer showed, and not the choice of the person. */ isPointed?: boolean }

/** What the person made, to send it or to change it later. `question` is `text` with the mentions in front. */
export type Written = { question: string; text: string; mentions: Mention[]; files: Attached[] }

/** Chosen at Send, even if the question has to wait for a drawing change. */
type Choice = Pick<Question, 'program' | 'service' | 'model' | 'effort' | 'search'>

export type Message = Written & Choice & {
  id: number
  /** A new one each time it is sent. */
  turn: string
  /** What it was about when it was first sent. */
  about?: About
  parts: Part[]
  state: 'running' | 'done' | 'stopped' | 'failed'
  problem?: unknown
  resetsAt?: number
  /** In milliseconds. */
  sentAt: number
  endedAt?: number
  /** In US dollars. */
  cost?: number
  /** What the answers cost that this one replaced. */
  earlierCost?: number
  /** What this one replaced, until the answer begins. */
  replaced?: Message[]
  /** The person changed the question, so their words are not in `replaced`. */
  isEdited?: true
}

/** Parts that did not change stay the same objects, so the page draws only the new one. */
export function withEvent(parts: Part[], event: Exclude<ChatEvent, { type: 'end' }>): Part[] {
  if (event.type === 'step') return [...parts, { type: 'step', step: event.step, state: 'running' }]
  if (event.type === 'request') return [...parts, { type: 'request', request: event.request }]
  if (event.type === 'request-end') {
    return parts.map((part) => (part.type === 'request' && part.request.id === event.id ? { ...part, ended: true, reply: event.reply } : part))
  }
  if (event.type === 'step-end') {
    return parts.map((part) => (part.type === 'step' && part.step.id === event.id ? { ...part, state: event.failed ? 'failed' : 'done', ...(event.shown && { shown: event.shown }), ...(event.drawn && { drawn: event.drawn }) } : part))
  }
  // What the AI draws is on the drawing, and its line in the chat says how much.
  if (event.type !== 'text') return parts
  const last = parts.at(-1)
  if (last?.type === 'text') return [...parts.slice(0, -1), { type: 'text', text: last.text + event.text }]
  // A new part is a new paragraph anyway.
  const text = event.text.trimStart()
  return text ? [...parts, { type: 'text', text }] : parts
}

/** The answer as the AI wrote it, in Markdown and without the steps. */
export const answerText = (parts: Part[]) => parts.flatMap((part) => (part.type === 'text' ? [part.text.trim()] : [])).join('\n\n')

/** Everything that was spent, also on answers that are gone. */
export const costOf = (messages: Message[]) => messages.reduce((sum, { cost = 0, earlierCost = 0 }) => sum + cost + earlierCost, 0)

/** Whether any attached file on this question has had its payload cleared from memory. */
export const hasEvictedFiles = (message: Pick<Message, 'files'>) => message.files.some(({ data }) => !data)

/**
 * Drops file payloads from older questions once total retained file bytes exceed the budget, keeping file names and
 * thumbnails so the chat still shows what was attached. Never strips a running turn, and nothing at all while one can still go back.
 */
export function trimFileMemory(all: Message[], budget = MAX_KEPT_FILE_BYTES): Message[] {
  // A question that was sent again may still fail. Then what it replaced comes back, and it takes no room itself.
  if (all.at(-1)?.replaced) return all
  let used = 0
  let exceeded = false
  let changed = false
  const next = [...all]
  for (let i = all.length - 1; i >= 0; i--) {
    const message = all[i]!
    const retained = message.files.reduce((sum, file) => sum + (file.data ? (file.size || file.data.length) : 0), 0)
    if (retained === 0) continue
    if (message.state === 'running') {
      used += retained
      if (used > budget) exceeded = true
      continue
    }
    if (!exceeded && used + retained <= budget) {
      used += retained
      continue
    }
    exceeded = true
    changed = true
    next[i] = { ...message, files: message.files.map((file) => (file.data ? { ...file, data: '' } : file)) }
  }
  return changed ? next : all
}

/** Sends one of the questions again, as it was or changed. It takes the place of the old one and of everything after it. */
export function resend(all: Message[], id: number, choice: Choice, changed?: Written & { about?: About }): Message[] {
  const at = all.findIndex((message) => message.id === id)
  const old = all[at]
  if (!old || all.at(-1)?.state === 'running' || (!changed && hasEvictedFiles(old))) return all
  const replaced = all.slice(at)
  const { question, text, mentions, files, about } = changed ?? old
  return [...all.slice(0, at), {
    id, turn: crypto.randomUUID(), ...choice, question, text, mentions, files, about, parts: [], state: 'running',
    sentAt: changed ? Date.now() : old.sentAt, earlierCost: costOf(replaced), replaced, ...(changed && { isEdited: true }),
  }]
}

/**
 * The end of an answer. One that did not even begin replaces nothing, so then the old messages come back. A question that
 * had failed before comes back with its new problem, and there is nothing more to say.
 */
export function settle(all: Message[], ended: Message): { all: Message[]; isUndone: boolean } {
  const { replaced, isEdited, state, parts, cost = 0 } = ended
  const at = all.findIndex(({ turn }) => turn === ended.turn)
  if (!replaced || state === 'done' || parts.length > 0) return { all: all.with(at, { ...ended, replaced: undefined }), isUndone: false }
  const last = replaced.at(-1)!
  const isUndone = isEdited === true || replaced.length > 1 || last.state !== 'failed'
  const { problem, resetsAt, endedAt } = ended
  const back = { ...last, earlierCost: (last.earlierCost ?? 0) + cost, ...(!isUndone && { state, problem, resetsAt, endedAt }) }
  return { all: [...all.slice(0, at), ...replaced.with(-1, back)], isUndone }
}
