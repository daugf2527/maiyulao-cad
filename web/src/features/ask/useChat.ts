import { useEffect, useEffectEvent, useRef, useState } from 'react'
import { MAX_KEPT, type ProgramId, type Reply, type Shown } from '../../../shared/chat.ts'
import { api, ApiError } from '../../lib/api.ts'
import type { DraftNews } from '../../lib/types.ts'
import { resend, settle, trimFileMemory, withEvent, type About, type Message, type Written } from './messages.ts'

type Options = {
  /** Which AI program answers. Absent defaults to Claude Code. */
  program?: ProgramId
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
  /** A question that was sent again did not begin, so the old messages are back. This is the one that failed or was stopped. */
  onUndone: (message: Message) => void
  /** The AI points at something in the drawing. `turn` is the same for everything in one answer. */
  onFollow: (shown: Shown, turn: string) => void
  /** An answer begins. */
  onStart: (turn: string) => void
  /** Something happened to what the AI draws. */
  onDraft: (news: DraftNews) => void
}

/** One chat about one drawing. It lives as long as the drawing is open, or until the person starts a new one. */
export function useChat({ about, program, service, model, effort, search, changing, shown, onUndone, onFollow, onStart, onDraft }: Options) {
  const choice = service ? { ...(program && { program }), service, model, effort, search } : undefined
  const [chat, setChat] = useState<string>(() => crypto.randomUUID())
  const [messages, setMessages] = useState<Message[]>([])
  /** The same list, for what happens before the page is drawn again. */
  const now = useRef<Message[]>([])
  const update = (next: Message[]) => {
    now.current = next
    setMessages(next)
  }
  /** How the last answer ended, also when the old messages are back. */
  const [outcome, setOutcome] = useState<Message['state']>()
  const finish = (ended: Message) => {
    const { all, isUndone } = settle(now.current, { ...ended, endedAt: Date.now() })
    update(trimFileMemory(all))
    setOutcome(ended.state)
    onDraft({ type: 'over', ...(ended.state === 'stopped' && { isStopped: true as const }) })
    if (isUndone) onUndone(ended)
  }
  /** The answer that is being made. Without one, a running message still waits for its turn. */
  const answer = useRef<AbortController | null>(null)
  // The stream can confirm a reply before its POST finishes, even when that response gets lost.
  const posting = useRef(new Set<string>())
  /** The helper knows a chat only after its first question. */
  const isKnown = useRef(false)
  const last = messages.at(-1)
  const running = last?.state === 'running'

  const followNow = useEffectEvent(onFollow)
  const startNow = useEffectEvent(onStart)
  const draftNow = useEffectEvent(onDraft)

  const run = useEffectEvent(async (next: Message) => {
    // React can run an effect of an older render after a stop, a new chat or the whole answer. A question that began is another object by then.
    if (!now.current.includes(next)) return
    const { turn, question, program: turnProgram, service, model, effort, search, files, about: first } = next
    const stop = new AbortController()
    answer.current = stop
    isKnown.current = true
    startNow(turn)
    // The helper keeps only the draft of the last question.
    draftNow({ type: 'gone' })
    /** Not there any more after a stop. */
    const message = () => now.current.find((one) => one.turn === turn && one.state === 'running')
    const change = (next: (message: Message) => Partial<Message>) =>
      update(now.current.map((one) => (one === message() ? { ...one, ...next(one) } : one)))
    const end = (more: Partial<Message>) => {
      const ended = message()
      if (ended) finish({ ...ended, ...more })
    }
    const after = now.current.map((one) => one.turn)
    /** So that it is told in the words of the program. */
    const of = (problem: unknown) => {
      if (problem instanceof ApiError) problem.program = turnProgram
      return problem
    }
    // Again means the same question, also when something else is selected now. After a change the new version counts, without what an answer showed.
    const { docId, layout, selected } = !first || first.docId === about.docId ? first ?? about : { ...about, selected: about.isPointed ? [] : about.selected }
    change(() => ({ about: { docId, layout, selected } }))
    try {
      for await (const event of api.ask(docId, { chat, turn, after: after.slice(0, after.indexOf(turn)).slice(-MAX_KEPT), ...(turnProgram && { program: turnProgram }), question, layout, selected, service, model, effort, search, draws: true, files: files.filter(({ data }) => data.length > 0).map(({ name, type, data }) => ({ name, type, data })) }, stop.signal)) {
        if (event.type === 'request-end') posting.current.delete(event.id)
        if (event.type !== 'end') {
          change(({ parts: before, replaced }) => {
            const parts = withEvent(before, event)
            return { parts, replaced: parts.length > 0 ? undefined : replaced }
          })
          // Until it begins, the old messages may come back, with all their files.
          update(trimFileMemory(now.current))
          if (event.type === 'step-end' && event.shown && message()) followNow(event.shown, turn)
          if (!message()) continue
          if (event.type === 'step' && event.step.tool === 'draw') draftNow({ type: 'begin', chat, docId, title: event.step.title, ...(turnProgram && { program: turnProgram }) })
          if (event.type === 'draw' || event.type === 'draw-gone') draftNow({ type: 'steps', chat, docId, event })
        } else {
          const { problem, cost } = event
          end(problem ? { state: 'failed', cost, problem: of(new ApiError(problem.code, problem.message)), resetsAt: problem.resetsAt } : { state: 'done', cost })
          return
        }
      }
      // Without its last line, the answer is not complete. The helper has stopped.
      throw new ApiError('HELPER_DOWN', 'The local helper did not answer.')
    } catch (problem) {
      // After a stop the message already says so, and this changes nothing.
      end({ state: 'failed', problem: of(problem) })
    } finally {
      if (answer.current === stop) answer.current = null
    }
  })
  useEffect(() => {
    if (last?.state === 'running' && !changing && !answer.current) void run(last)
  }, [changing, last])

  const send = (written: Written) => {
    const before = now.current.at(-1)
    if (!choice || before?.state === 'running' || !written.text.trim()) return
    update(trimFileMemory([...now.current, { ...written, id: (before?.id ?? 0) + 1, turn: crypto.randomUUID(), ...choice, parts: [], state: 'running', sentAt: Date.now() }]))
  }
  const abort = () => {
    answer.current?.abort()
    answer.current = null
  }
  const stop = () => {
    abort()
    const stopped = now.current.find(({ state }) => state === 'running')
    if (stopped) finish({ ...stopped, state: 'stopped' })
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
        update(now.current.map((message) => (message.state === 'running' ? { ...message, parts: withEvent(message.parts, event) } : message)))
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
    outcome,
    /** What the AI wants to know from the person now. */
    request: request?.type === 'request' ? request.request : undefined,
    reply,
    send,
    stop,
    /** Sends a question again, as it was. Everything after it is gone, also for the AI. */
    again: (id: number) => {
      if (choice) update(resend(now.current, id, choice))
    },
    /** The same with other words. It is about what the person sees now, or about its old objects when they selected nothing since. */
    edit: (id: number, written: Written) => {
      if (!choice) return
      const old = now.current.find((message) => message.id === id)?.about
      const chosen = about.isPointed ? [] : about.selected
      const isSame = old?.docId === about.docId && old.layout === about.layout && chosen.length === 0
      update(resend(now.current, id, choice, { ...written, about: isSame ? old : { docId: about.docId, layout: about.layout, selected: chosen } }))
    },
    startNew: () => {
      abort()
      update([])
      onDraft({ type: 'gone' })
      setChat(crypto.randomUUID())
    },
  }
}
