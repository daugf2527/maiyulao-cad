import { randomUUID } from 'node:crypto'
import type { ChatEvent, PersonQuestion, Reply, Request } from '../../shared/chat.ts'
import { CliError } from '../cli/run.ts'
import type { Person } from './tools.ts'

/** What a chat remembers about its questions to the person. */
export type Waiting = {
  /** What the AI wants to know from the person now. */
  requests: Map<string, { kind: Request['kind']; reply: (reply: Reply) => void }>
  /** When the last of them ended. */
  askedUntil: number
  /** The person allowed every search in this chat. */
  canAlwaysSearch?: boolean
}

/** Shows the person something that the AI wants to know, and waits for the reply. `signal` ends with the answer. */
export function personFor(chat: Waiting, search: boolean, signal: AbortSignal, send: (event: ChatEvent) => void, onRefused: (words: string) => void): Person {
  const show = (about: { kind: 'questions'; questions: PersonQuestion[] } | { kind: 'search'; words: string }, gone: AbortSignal) =>
    new Promise<Reply>((resolve, reject) => {
      // Not a number that starts again in each chat, or the page could take a reply for another question.
      const id = randomUUID()
      const ended = AbortSignal.any([signal, gone])
      const end = () => {
        ended.removeEventListener('abort', stop)
        chat.requests.delete(id)
        chat.askedUntil = Date.now()
        send({ type: 'request-end', id })
      }
      const refuse = () => reject(new CliError('STOPPED', 'The answer was stopped.'))
      const stop = () => {
        end()
        refuse()
      }
      if (ended.aborted) return refuse()
      ended.addEventListener('abort', stop)
      const reply = (said: Reply) => {
        end()
        resolve(said)
      }
      chat.requests.set(id, { kind: about.kind, reply })
      send({ type: 'request', request: { id, ...about } })
    })
  return {
    ask: (questions, gone) => show({ kind: 'questions', questions }, gone),
    allowSearch: search ? async (words, gone) => {
      if (chat.canAlwaysSearch) return true
      const reply = await show({ kind: 'search', words }, gone)
      const permission = 'permission' in reply ? reply.permission : 'no'
      if (permission === 'always') {
        chat.canAlwaysSearch = true
        // Those that wait already are searches in this chat too.
        for (const other of chat.requests.values()) if (other.kind === 'search') other.reply({ permission: 'once' })
      }
      if (permission === 'no') onRefused(words)
      return permission !== 'no'
    } : undefined,
  }
}
