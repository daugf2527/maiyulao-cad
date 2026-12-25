import type { ChatEvent, PersonQuestion, Reply, Request } from '../../shared/chat.ts'
import { CliError } from '../cli/run.ts'
import type { Person } from './tools.ts'

/** What a chat remembers about its questions to the person. */
export type Waiting = {
  /** What the AI wants to know from the person now, by its number. */
  requests: Map<number, { kind: Request['kind']; reply: (reply: Reply) => void }>
  requestCount: number
  /** The person allowed every search in this chat. */
  canAlwaysSearch?: boolean
}

/** Shows the person something that the AI wants to know, and waits for the reply. */
export function personFor(chat: Waiting, search: boolean, signal: AbortSignal, send: (event: ChatEvent) => void, onRefused: (words: string) => void): Person {
  const show = (about: { kind: 'questions'; questions: PersonQuestion[] } | { kind: 'search'; words: string }) => {
    const id = ++chat.requestCount
    return new Promise<Reply>((resolve, reject) => {
      const stop = () => reject(new CliError('STOPPED', 'The answer was stopped.'))
      if (signal.aborted) return stop()
      signal.addEventListener('abort', stop, { once: true })
      chat.requests.set(id, { kind: about.kind, reply: resolve })
      send({ type: 'request', request: { id, ...about } })
    }).finally(() => chat.requests.delete(id))
  }
  return {
    ask: (questions) => show({ kind: 'questions', questions }),
    allowSearch: search ? async (words) => {
      if (chat.canAlwaysSearch) return true
      const reply = await show({ kind: 'search', words })
      const permission = 'permission' in reply ? reply.permission : 'no'
      if (permission === 'always') chat.canAlwaysSearch = true
      if (permission === 'no') onRefused(words)
      return permission !== 'no'
    } : undefined,
  }
}
