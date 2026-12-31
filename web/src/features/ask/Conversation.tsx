import { memo, useEffect, useLayoutEffect, useRef, useState, type Ref, type RefObject } from 'react'
import { PencilIcon, RotateCcwIcon, SparklesIcon } from 'lucide-react'
import type { Shown } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { dollars } from '../../lib/format'
import { IconButton } from '../../ui/Buttons'
import { fluidHeight, slideFrom } from '../../ui/fluidHeight'
import { ScrollArea } from '../../ui/ScrollArea'
import { tip } from '../../ui/tip'
import { Answer } from './Answer'
import { EditBox } from './EditBox'
import { FileRow } from './FileRow'
import { lendKeyboard, takeLostKeyboard } from './keyboard'
import { answerText, costOf, hasEvictedFiles, type Message } from './messages'
import { MessageTools } from './MessageTools'
import { ProblemText } from './ProblemText'
import { ReplyRow } from './ReplyRow'
import { StepRow } from './StepRow'
import type { Edit } from './useEdit'
import { useToday } from './useToday'

/** This close to the end, the person reads along, and the end stays in view. */
const NEAR = 40

type Props = {
  messages: Message[]
  lastQuestion: Ref<HTMLParagraphElement>
  edit: Edit
  /** An answer is being made, so nothing can go back now. */
  isBusy: boolean
  canSend: boolean
  /** Sends the question that is open in `edit`. */
  onEdit: () => void
  onAgain: (id: number) => void
  /** Goes to something that the AI pointed at. */
  onShow: (shown: Shown) => void
  /** The person pays for each answer, so they see what it cost. */
  pays: boolean
}

export function Conversation({ messages, lastQuestion, edit, isBusy, canSend, onEdit, onAgain, onShow, pays }: Props) {
  const { t } = useI18n()
  const area = useRef<HTMLDivElement>(null)
  const lastPaid = messages.findLast(({ cost, earlierCost }) => cost || earlierCost)
  const total = costOf(messages)
  const today = useToday()
  const isAtEnd = useRef(true)
  /** Where the question was that goes back, so the chat can move from there. */
  const goingBack = useRef<{ id: number; top: number } | null>(null)
  const topOf = (id: number) => area.current?.querySelector(`[data-id="${id}"]`)?.getBoundingClientRect().top ?? 0
  /** The newest, for the questions above that are not drawn again with every piece of an answer. */
  const latest = useRef({ edit, onEdit, onAgain, onShow })
  useLayoutEffect(() => {
    latest.current = { edit, onEdit, onAgain, onShow }
  })
  const [actions] = useState((): Actions => {
    const goBack = (id: number) => (goingBack.current = { id, top: topOf(id) })
    return {
      start: (message) => latest.current.edit.start(message),
      send: (id) => {
        goBack(id)
        latest.current.onEdit()
      },
      again: (message) => {
        if (hasEvictedFiles(message)) {
          latest.current.edit.start(message)
          return
        }
        goBack(message.id)
        latest.current.onAgain(message.id)
      },
      show: (shown) => latest.current.onShow(shown),
    }
  })
  useLayoutEffect(() => {
    const box = area.current
    if (!box) return
    if (messages.at(-1)?.parts.length === 0) isAtEnd.current = true
    if (isAtEnd.current) box.scrollTop = box.scrollHeight
    const from = goingBack.current
    goingBack.current = null
    if (!from) return
    slideFrom(from.top - topOf(from.id), [...box.children])
    // The button that was pressed is gone, and the next keys are not for the drawing.
    lendKeyboard(box)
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
    <ScrollArea ref={area} role="log" aria-label={t.ask.chat} data-keeps-keys className="flex min-h-0 flex-1 flex-col gap-4 p-3 outline-none contain-content">
      {messages.map((message) => {
        const { id, cost = 0 } = message
        const isLast = message === messages.at(-1)
        return (
          <Exchange
            key={id}
            message={message}
            isLast={isLast}
            today={today}
            question={isLast ? lastQuestion : undefined}
            edit={edit.open?.id === id ? edit : undefined}
            isBlocked={isBusy || edit.open !== null}
            canSend={canSend && !isBusy}
            actions={actions}
            area={area}
            cost={pays && cost ? dollars(cost) : undefined}
            total={pays && message === lastPaid && total > cost ? dollars(total) : undefined}
          />
        )
      })}
    </ScrollArea>
  )
}

type Actions = { start: (message: Message) => void; send: (id: number) => void; again: (message: Message) => void; show: (shown: Shown) => void }

type ExchangeProps = {
  message: Message
  isLast: boolean
  today: string
  question?: Ref<HTMLParagraphElement>
  /** Only when this question is open. */
  edit?: Edit
  /** Nothing can go back now. */
  isBlocked: boolean
  canSend: boolean
  actions: Actions
  area: RefObject<HTMLElement | null>
  /** Of this answer, and at the end also of the whole chat. */
  cost?: string
  total?: string
}

const Exchange = memo(({ message, isLast, today, question: ref, edit, isBlocked, canSend, actions, area, cost, total }: ExchangeProps) => {
  const { t } = useI18n()
  const { id, question, files, parts, state, problem, resetsAt, sentAt, endedAt } = message
  const last = parts.at(-1)
  const isRunning = state === 'running'
  const isOpen = Boolean(edit?.open)
  const editButton = useRef<HTMLButtonElement>(null)
  const wasOpen = useRef(false)
  useEffect(() => {
    if (wasOpen.current && !isOpen) {
      takeLostKeyboard(editButton.current)
      // During an answer that button is off.
      if (area.current) lendKeyboard(area.current)
    }
    wasOpen.current = isOpen
  }, [isOpen, area])
  const again = () => actions.again(message)
  /** Says so when more goes than the answer to this question. */
  const label = (name: string) => (isLast ? name : t.ask.goesBack(name))
  return (
    <div data-id={id} className="flex flex-col gap-2">
      <div ref={fluidHeight} className="message flex flex-col gap-2">
        {edit?.open ? <EditBox edit={{ ...edit, open: edit.open }} canSend={canSend} sendLabel={isLast ? undefined : label(t.ask.send)} onSend={() => actions.send(id)} /> : (
          <>
            {files.length > 0 && <FileRow files={files} />}
            <p ref={ref} className="ml-6 self-end rounded-lg bg-track px-2.5 py-1.5 wrap-anywhere whitespace-pre-wrap text-ink">{question}</p>
            <MessageTools at={sentAt} today={today} copies={question} className="message-tools-end self-end">
              <IconButton ref={editButton} label={t.ask.edit} className="quiet" disabled={isBlocked} onClick={() => actions.start(message)}><PencilIcon className="size-[11px]" /></IconButton>
            </MessageTools>
          </>
        )}
      </div>
      <div className="message flex flex-col gap-2">
        {parts.map((part, i) => (part.type === 'text' ? <Answer key={i} text={part.text} /> : part.type === 'request' ? <ReplyRow key={i} {...part} running={isRunning} /> : <StepRow key={i} {...part} running={isRunning && part.state === 'running'} onShow={actions.show} />))}
        {isRunning && (!last || (last.type === 'step' && last.state !== 'running') || (last.type === 'request' && (last.reply || last.ended) && !parts.some((part) => part.type === 'step' && part.state === 'running'))) && (
          <p role="status" className="flex animate-pulse items-center gap-2 text-xs text-muted motion-reduce:animate-none">
            <SparklesIcon className="size-3.5 shrink-0" aria-hidden="true" />{t.ask.thinking}
          </p>
        )}
        {(cost || total) && <p {...tip(t.ask.costHint)} className="flex justify-between text-xs text-muted tabular-nums"><span>{cost}</span>{total && <span>{t.ask.costInChat(total)}</span>}</p>}
        {state === 'stopped' && <p className="text-xs text-muted">{t.ask.stopped}</p>}
        {state === 'failed' && (
          <div role="alert" className="flex flex-col items-start gap-2 rounded-lg bg-bad-soft p-3 text-xs text-ink">
            <p><ProblemText problem={problem} resetsAt={resetsAt} /></p>
            {isLast && <button type="button" className="control outlined px-2.5" disabled={isBlocked} onClick={again}>{t.common.tryAgain}</button>}
          </div>
        )}
        <MessageTools at={isRunning ? undefined : endedAt} today={today} copies={answerText(parts)} shown={isLast}>
          {!(isLast && state === 'failed') && <IconButton label={label(t.common.tryAgain)} className="quiet" disabled={isBlocked} onClick={again}><RotateCcwIcon className="size-[11px]" /></IconButton>}
        </MessageTools>
      </div>
    </div>
  )
})
