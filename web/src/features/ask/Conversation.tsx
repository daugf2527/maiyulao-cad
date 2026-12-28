import { useEffect, useLayoutEffect, useRef, type Ref } from 'react'
import { SparklesIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { errorText } from '../../lib/api'
import { dollars } from '../../lib/format'
import { ScrollArea } from '../../ui/ScrollArea'
import { tip } from '../../ui/tip'
import { Answer } from './Answer'
import { FileRow } from './FileRow'
import { ReplyRow } from './ReplyRow'
import { StepRow } from './StepRow'
import type { Message } from './useChat'

/** This close to the end, the person reads along, and the end stays in view. */
const NEAR = 40

type Props = { messages: Message[]; lastQuestion: Ref<HTMLParagraphElement>; onAgain: () => void; /** The person pays for each answer, so they see what it cost. */ pays: boolean }

export function Conversation({ messages, lastQuestion, onAgain, pays }: Props) {
  const { t } = useI18n()
  const area = useRef<HTMLDivElement>(null)
  const lastPaid = messages.findLast(({ cost }) => cost)
  const total = messages.reduce((sum, { cost = 0 }) => sum + cost, 0)
  const isAtEnd = useRef(true)
  useLayoutEffect(() => {
    const box = area.current
    if (!box) return
    if (messages.at(-1)?.parts.length === 0) isAtEnd.current = true
    if (isAtEnd.current) box.scrollTop = box.scrollHeight
  }, [messages])
  useEffect(() => {
    const box = area.current
    if (!box) return
    const onScroll = () => {
      // A closed panel has no size, and says nothing about where the person was.
      if (box.clientHeight > 0) isAtEnd.current = box.scrollTop + box.clientHeight >= box.scrollHeight - NEAR
    }
    // A question of the AI takes room from below, and more may have come while the panel was closed.
    const observer = new ResizeObserver(() => isAtEnd.current && (box.scrollTop = box.scrollHeight))
    observer.observe(box)
    box.addEventListener('scroll', onScroll, { passive: true })
    return () => {
      observer.disconnect()
      box.removeEventListener('scroll', onScroll)
    }
  }, [])
  return (
    <ScrollArea ref={area} role="log" aria-label={t.ask.chat} className="flex min-h-0 flex-1 flex-col gap-4 p-3 contain-content">
      {messages.map((message) => {
        const isLast = message === messages.at(-1)
        return <Exchange key={message.id} message={message} question={isLast ? lastQuestion : undefined} onAgain={isLast ? onAgain : undefined} costs={pays && message.cost ? [message.cost, ...(message === lastPaid && messages.length > 1 ? [total] : [])].map(dollars) : undefined} />
      })}
    </ScrollArea>
  )
}

function Exchange({ message, question: ref, onAgain, costs }: { message: Message; question?: Ref<HTMLParagraphElement>; onAgain?: () => void; /** Of this answer, and at the end also of the whole chat. */ costs?: string[] }) {
  const { t, language } = useI18n()
  const { question, files, parts, state, problem, resetsAt } = message
  const last = parts.at(-1)
  const time = resetsAt && new Date(resetsAt).toLocaleString(language, { weekday: 'short', hour: 'numeric', minute: '2-digit' })
  return (
    <div className="flex flex-col gap-2">
      {files && <FileRow files={files} />}
      <p ref={ref} className="ml-6 self-end rounded-lg bg-track px-2.5 py-1.5 wrap-anywhere whitespace-pre-wrap text-ink">{question}</p>
      {parts.map((part, i) => (part.type === 'text' ? <Answer key={i} text={part.text} /> : part.type === 'request' ? <ReplyRow key={i} {...part} running={state === 'running'} /> : <StepRow key={i} {...part} running={state === 'running' && part.state === 'running'} />))}
      {state === 'running' && (!last || (last.type === 'step' && last.state !== 'running') || (last.type === 'request' && (last.reply || last.ended) && !parts.some((part) => part.type === 'step' && part.state === 'running'))) && (
        <p role="status" className="flex animate-pulse items-center gap-2 text-xs text-muted motion-reduce:animate-none">
          <SparklesIcon className="size-3.5 shrink-0" aria-hidden="true" />{t.ask.thinking}
        </p>
      )}
      {costs && <p {...tip(t.ask.costHint)} className="flex justify-between text-xs text-muted tabular-nums"><span>{costs[0]}</span>{costs[1] && <span>{t.ask.costInChat(costs[1])}</span>}</p>}
      {state === 'stopped' && <p className="text-xs text-muted">{t.ask.stopped}</p>}
      {state === 'failed' && (
        <div role="alert" className="flex flex-col items-start gap-2 rounded-lg bg-bad-soft p-3 text-xs text-ink">
          <p>{errorText(problem, t)}{time && ` ${t.ask.resets(time)}`}</p>
          {onAgain && <button type="button" className="control outlined px-2.5" onClick={onAgain}>{t.common.tryAgain}</button>}
        </div>
      )}
    </div>
  )
}
