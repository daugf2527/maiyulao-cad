import { useEffect, useEffectEvent, useRef, useState } from 'react'
import type { ChatEvent, Reply, Request, Step } from '../../../shared/chat.ts'
import { api, ApiError } from '../../lib/api.ts'
import type { Attached } from './readFile.ts'

/** An answer is words, steps and requests to the person, in the order they came. */
export type Part =
  | { type: 'text'; text: string }
  | { type: 'step'; step: Step; state: 'running' | 'done' | 'failed' }
  | { type: 'request'; request: Request; reply?: Reply; /** The AI does not wait for a reply any more. */ ended?: true }

export type Message = {
  id: number
  question: string
  files?: Attached[]
  /** What it was about when it was first sent. */
  about?: About
  parts: Part[]
  state: 'running' | 'done' | 'stopped' | 'failed'
  problem?: unknown
  /** In US dollars, with the tries before that failed. */
  cost?: number
  resetsAt?: number
}

/** An answered or stopped question cannot be sent again, so only the names and small pictures of its files stay. */
const withoutData = (message: Message): Message =>
  message.files ? { ...message, files: message.files.map((file) => ({ ...file, data: '' })) } : message

/** Parts that did not change stay the same objects, so the page draws only the new one. */
function withEvent(parts: Part[], event: Exclude<ChatEvent, { type: 'end' }>): Part[] {
  if (event.type === 'step') return [...parts, { type: 'step', step: event.step, state: 'running' }]
  if (event.type === 'request') return [...parts, { type: 'request', request: event.request }]
  if (event.type === 'request-end') {
    return parts.map((part) => (part.type === 'request' && part.request.id === event.id ? { ...part, ended: true, reply: event.reply } : part))
  }
  if (event.type === 'step-end') {
    return parts.map((part) => (part.type === 'step' && part.step.id === event.id ? { ...part, state: event.failed ? 'failed' : 'done' } : part))
  }
  const last = parts.at(-1)
  if (last?.type === 'text') return [...parts.slice(0, -1), { type: 'text', text: last.text + event.text }]
  // A new part is a new paragraph anyway.
  const text = event.text.trimStart()
  return text ? [...parts, { type: 'text', text }] : parts
}

/** What the question is about, at the moment it is sent. */
export type About = { docId: string; layout: string; selected: string[] }

type Options = {
  /** Absent until the person agrees. */
  service?: string
  about: About
  /** What the person chose. It counts for the next question, also in the middle of a chat. */
  model?: string
  effort?: string
  search?: boolean
  /** A change is still on its way to the CLI. The question waits for it, so the answer is about what the person sees. */
  changing: boolean
  /** False while nobody sees the chat. */
  shown: boolean
}

type Pending = { id: number; service: string } & Pick<Options, 'model' | 'effort' | 'search'>

/** One chat about one drawing. It lives as long as the drawing is open, or until the person starts a new one. */
export function useChat({ about, service, model, effort, search, changing, shown }: Options) {
  const [chat, setChat] = useState<string>(() => crypto.randomUUID())
  const [messages, setMessages] = useState<Message[]>([])
  /** The answer that is being made. */
  const answer = useRef<AbortController | null>(null)
  /** The question that has not gone out yet. React can run an effect of an older render after a stop, a new chat or the whole answer, and a question goes out only once. */
  const waiting = useRef<Pending>(undefined)
  const queue = (id: number, agreed: string) => {
    waiting.current = { id, service: agreed, model, effort, search }
  }
  /** Also counts over a new chat, so no two questions have the same number. */
  const count = useRef(0)
  // The stream can confirm a reply before its POST finishes, even when that response gets lost.
  const posting = useRef(new Set<string>())
  /** The helper knows a chat only after its first question. */
  const isKnown = useRef(false)
  const last = messages.at(-1)
  const running = last?.state === 'running'

  const run = useEffectEvent(async ({ id, question, files = [], about: first }: Message, { service, model, effort, search }: Pending) => {
    const stop = new AbortController()
    answer.current = stop
    waiting.current = undefined
    isKnown.current = true
    const change = (next: (message: Message) => Partial<Message>) =>
      setMessages((all) => all.map((message) => (message.id === id && message.state === 'running' ? { ...message, ...next(message) } : message)))
    // Again means the same question, also when something else is selected now. After a change the new version counts.
    const { docId, layout, selected } = first?.docId === about.docId ? first : about
    change(() => ({ about: { docId, layout, selected } }))
    try {
      for await (const event of api.ask(docId, { chat, question, layout, selected, service, model, effort, search, files: files.map(({ name, type, data }) => ({ name, type, data })) }, stop.signal)) {
        if (event.type === 'request-end') posting.current.delete(event.id)
        if (event.type !== 'end') change(({ parts }) => ({ parts: withEvent(parts, event) }))
        else {
          const { problem, cost = 0 } = event
          change((message) => {
            const total = (message.cost ?? 0) + cost
            return problem ? { state: 'failed', cost: total, problem: new ApiError(problem.code, problem.message), resetsAt: problem.resetsAt } : { ...withoutData(message), state: 'done', cost: total }
          })
          return
        }
      }
      // Without its last line, the answer is not complete. The helper has stopped.
      throw new ApiError('HELPER_DOWN', 'The local helper did not answer.')
    } catch (problem) {
      // After a stop the message already says so, and this changes nothing.
      change(() => ({ state: 'failed', problem }))
    } finally {
      if (answer.current === stop) answer.current = null
    }
  })
  useEffect(() => {
    const pending = waiting.current
    if (last?.state === 'running' && !changing && pending?.id === last.id) void run(last, pending)
  }, [changing, last])

  const send = (question: string, files: Attached[] = []) => {
    if (!service || running || waiting.current !== undefined || !question.trim()) return
    const id = ++count.current
    queue(id, service)
    // A failed question before this one is not offered again.
    setMessages((all) => [...all.map(withoutData), { id, question: question.trim(), ...(files.length > 0 && { files }), parts: [], state: 'running' }])
  }
  const stop = () => {
    waiting.current = undefined
    answer.current?.abort()
    answer.current = null
    setMessages((all) => all.map((message) => (message.state === 'running' ? { ...withoutData(message), state: 'stopped' } : message)))
  }

  /** The first thing that the AI still waits for. */
  const request = running ? last?.parts.find((part) => part.type === 'request' && !part.reply && !part.ended) : undefined
  // Wait for confirmation before showing another request. Otherwise a later Always can overtake a No.
  const reply = async (id: string, said: Reply) => {
    const pending = posting.current
    if (pending.has(id)) return
    pending.add(id)
    try {
      await api.reply(chat, id, said)
      if (pending.has(id)) {
        const event = { type: 'request-end' as const, id, reply: said }
        setMessages((all) => all.map((message) => message.state === 'running' ? { ...message, parts: withEvent(message.parts, event) } : message))
      }
    } catch (error) {
      if (pending.has(id)) throw error
    } finally {
      pending.delete(id)
    }
  }

  const stopNow = useEffectEvent(stop)

  useEffect(() => {
    const end = () => {
      answer.current?.abort()
      if (isKnown.current) api.endChat(chat)
      isKnown.current = false
    }
    // Also when the browser keeps the page for the Back button: it may throw it away later without a word.
    const leave = () => {
      stopNow()
      end()
    }
    window.addEventListener('pagehide', leave)
    return () => {
      window.removeEventListener('pagehide', leave)
      end()
    }
  }, [chat])

  const isIdle = !shown && !running
  const wasUsed = messages.length > 0
  useEffect(() => {
    if (isIdle && wasUsed) api.restChat(chat)
  }, [isIdle, wasUsed, chat])

  return {
    messages,
    running,
    /** What the AI wants to know from the person now. */
    request: request?.type === 'request' ? request.request : undefined,
    reply,
    send,
    stop,
    /** Sends the last question again, in place of the answer that failed. */
    again: () => {
      if (!service || last?.state !== 'failed' || waiting.current !== undefined) return
      queue(last.id, service)
      setMessages((all) => all.map((message) => (message === all.at(-1) ? { ...message, parts: [], state: 'running', problem: undefined, resetsAt: undefined } : message)))
    },
    startNew: () => {
      stop()
      setMessages([])
      setChat(crypto.randomUUID())
    },
  }
}
