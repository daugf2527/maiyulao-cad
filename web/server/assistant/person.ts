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
export function personFor(chat: Waiting, search: boolean, signal: AbortSignal, send: (event: ChatEvent) => void): Person {
  const show = (about: { kind: 'questions'; questions: PersonQuestion[] } | { kind: 'search'; words: string } | { kind: 'more'; drawn: number }, gone: AbortSignal) =>
    new Promise<Reply>((resolve, reject) => {
      // Not a number that starts again in each chat, or the page could take a reply for another question.
      const id = randomUUID()
      const ended = AbortSignal.any([signal, gone])
      const end = (reply?: Reply) => {
        ended.removeEventListener('abort', stop)
        chat.requests.delete(id)
        chat.askedUntil = Date.now()
        send({ type: 'request-end', id, reply })
      }
      const refuse = () => reject(new CliError('STOPPED', 'The answer was stopped.'))
      const stop = () => {
        end()
        refuse()
      }
      if (ended.aborted) return refuse()
      ended.addEventListener('abort', stop)
      const reply = (said: Reply) => {
        if (about.kind === 'questions') {
          const answers = 'answers' in said ? said.answers : []
          if (answers.length !== about.questions.length || about.questions.some(({ several, choices }, i) =>
            (!several || !choices.length) && (answers[i]?.length ?? 0) > 1)) {
            throw new CliError('BAD_REQUEST', 'Answer or skip each question.')
          }
        }
        if (about.kind === 'more' && 'permission' in said && said.permission === 'always') throw new CliError('BAD_REQUEST', 'This can only be allowed once.')
        end(said)
        resolve(said)
      }
      chat.requests.set(id, { kind: about.kind, reply })
      send({ type: 'request', request: { id, ...about } })
    })
  return {
    ask: (questions, gone) => show({ kind: 'questions', questions }, gone),
    allowMore: async (drawn, gone) => {
      const reply = await show({ kind: 'more', drawn }, gone)
      return 'permission' in reply && reply.permission === 'once'
    },
    allowSearch: search ? async (words, gone) => {
      if (chat.canAlwaysSearch) return true
      const reply = await show({ kind: 'search', words }, gone)
      const permission = 'permission' in reply ? reply.permission : 'no'
      if (permission === 'always') {
        chat.canAlwaysSearch = true
        // Those that wait already are searches in this chat too.
        for (const other of chat.requests.values()) if (other.kind === 'search') other.reply({ permission: 'once' })
      }
      return permission !== 'no'
    } : undefined,
  }
}
