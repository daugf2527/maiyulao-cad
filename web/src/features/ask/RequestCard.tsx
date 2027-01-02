import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode, type Ref } from 'react'
import { ArrowLeftIcon, ArrowRightIcon, CheckIcon, GlobeIcon, MessageCircleQuestionMarkIcon, PencilIcon, PencilRulerIcon, SquareIcon } from 'lucide-react'
import { MAX_QUESTION, type PersonQuestion, type Reply, type Request } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { IconButton } from '../../ui/Buttons'
import { joinRefs } from '../../ui/joinRefs'
import { isComposing, takeKeyboard } from './keyboard'

/** Someone may still be writing, or click twice. That must not answer a question that they have not seen yet. */
const CALM_MS = 600

/** What the person picked and wrote for one question. */
type Answer = { picked: string[]; own: string }
/** How far the person is. It outlives the card, so closing the chat loses nothing. */
export type Progress = { id: string; index: number; answers: Answer[]; replies: (string[] | null)[] }

type Props = {
  ref?: Ref<HTMLDivElement>
  request: Request
  progress?: Progress
  onProgress: (progress: Progress) => void
  onReply: (reply: Reply) => void
  onStop: () => void
}

/** Something that the AI wants to know. It takes the place of the question field until the person answers or stops. */
export function RequestCard({ ref, request, progress, onProgress, onReply, onStop }: Props) {
  const { ask } = useI18n().t
  if (request.kind === 'questions') {
    const { id, questions } = request
    const now = progress?.id === id ? progress : { id, index: 0, answers: questions.map(firstAnswer), replies: [] }
    return <Questions ref={ref} questions={questions} progress={now} onProgress={onProgress} onReply={(answers) => onReply({ answers })} onStop={onStop} />
  }
  const isSearch = request.kind === 'search'
  const Icon = isSearch ? GlobeIcon : PencilRulerIcon
  return (
    <Card ref={ref} icon={<Icon className="size-3.5" />} title={ask.permission} question={isSearch ? ask.maySearch : ask.mayDraw} onStop={onStop}>
      <p className="mb-2 min-h-8 overflow-y-auto px-1.5 text-xs break-words text-muted">{isSearch ? ask.onlyThese(request.words) : ask.drawnSoFar(request.drawn)}</p>
      <div className="flex shrink-0 gap-1">
        <button type="button" className="control outlined flex-1 text-xs text-ink" onClick={() => onReply({ permission: 'no' })}>{ask.no}</button>
        <button type="button" className="primary flex-1 text-xs" onClick={() => onReply({ permission: 'once' })}>{ask.yesOnce}</button>
      </div>
      {isSearch && <button type="button" className="control mt-0.5 w-full shrink-0 text-xs" onClick={() => onReply({ permission: 'always' })}>{ask.always}</button>}
    </Card>
  )
}

const firstAnswer = ({ choices, several }: PersonQuestion): Answer => {
  const good = choices.filter(({ recommended }) => recommended).map(({ name }) => name)
  return { picked: several ? good : good.slice(0, 1), own: '' }
}
const wordsOf = ({ picked, own }: Answer) => [...picked, ...(own.trim() ? [own.trim()] : [])]

type QuestionsProps = Pick<Props, 'ref' | 'onProgress' | 'onStop'> & { questions: PersonQuestion[]; progress: Progress; onReply: (answers: (string[] | null)[]) => void }

function Questions({ ref, questions, progress, onProgress, onReply, onStop }: QuestionsProps) {
  const { ask } = useI18n().t
  const { index, answers, replies } = progress
  const { question, choices, several } = questions[index]!
  const answer = answers[index]!
  const words = wordsOf(answer)
  const isLast = index === questions.length - 1

  const change = (next: Answer) => onProgress({ ...progress, answers: answers.map((one, i) => (i === index ? next : one)) })
  const pick = (name: string) => {
    const { picked, own } = answer
    if (!several) change({ picked: [name], own: '' })
    else change({ picked: picked.includes(name) ? picked.filter((one) => one !== name) : choices.map((one) => one.name).filter((one) => one === name || picked.includes(one)), own })
  }
  const go = (reply: string[] | null) => {
    const next = [...replies.slice(0, index), reply]
    if (isLast) onReply(next)
    else onProgress({ ...progress, replies: next, index: index + 1 })
  }
  const onKey = (event: KeyboardEvent, isWriting: boolean) => {
    const way = isWriting ? 0 : event.key === 'ArrowDown' ? 1 : event.key === 'ArrowUp' ? -1 : 0
    if (way !== 0 && choices.length > 0) {
      const buttons = [...event.currentTarget.querySelectorAll<HTMLElement>('.choice')]
      const focused = buttons.indexOf(document.activeElement as HTMLElement)
      const from = focused >= 0 ? focused : choices.findIndex(({ name }) => answer.picked.includes(name))
      const to = from < 0 ? (way > 0 ? 0 : choices.length - 1) : (from + way + choices.length) % choices.length
      buttons[to]?.focus()
      if (!several) pick(choices[to]!.name)
      return true
    }
    if (event.key === 'Enter' && words.length > 0 && choices.length > 0) {
      go(words)
      return true
    }
    const choice = isWriting ? undefined : choices[Number(event.key) - 1]
    if (choice) pick(choice.name)
    return choice !== undefined
  }

  const back = index > 0 && (
    <button type="button" className="control px-2 text-xs" onClick={() => onProgress({ ...progress, index: index - 1 })}><ArrowLeftIcon className="size-3" aria-hidden="true" />{ask.back}</button>
  )
  return (
    <Card
      ref={ref}
      icon={<MessageCircleQuestionMarkIcon className="size-3.5" />}
      title={questions.length > 1 ? ask.questionOf(index + 1, questions.length) : ask.aiAsks}
      question={question}
      step={index}
      onKey={onKey}
      onStop={onStop}
    >
      {choices.length === 0 ? (
        <>
          <div className="flex gap-1">
            <button type="button" className="control outlined flex-1 text-xs text-ink" onClick={() => go([ask.no])}>{ask.no}</button>
            <button type="button" className="primary flex-1 text-xs" onClick={() => go([ask.yes])}>{ask.yes}</button>
          </div>
          <div className="mt-0.5 flex gap-0.5">{back}<button type="button" className="control px-2 text-xs" onClick={() => go(null)}>{ask.skip}</button></div>
        </>
      ) : (
        <>
          <div role={several ? 'group' : 'radiogroup'} aria-label={question} className="-mx-0.5 flex min-h-14 flex-col gap-0.5 overflow-y-auto px-0.5 py-px">
            {choices.map(({ name, detail, recommended }, i) => (
              <button
                key={name}
                type="button"
                role={several ? 'checkbox' : 'radio'}
                aria-checked={answer.picked.includes(name)}
                className="choice"
                onClick={() => pick(name)}
              >
                <kbd className="grid size-5 shrink-0 place-items-center rounded-[5px] border border-line bg-track font-sans text-[11px] font-medium text-ink" aria-hidden="true">{i + 1}</kbd>
                <span className="min-w-0 flex-1 break-words">
                  <span className="flex flex-wrap items-center gap-x-1.5">
                    <span className="min-w-0 font-medium text-ink">{name}</span>
                    {recommended && <span className="rounded bg-accent-soft px-1.5 text-[11px] text-accent-ink">{ask.recommended}</span>}
                  </span>
                  {detail && <span className="block text-xs text-muted">{detail}</span>}
                </span>
                <CheckIcon className="choice-check mt-0.5 size-3.5 shrink-0 text-accent-ink" aria-hidden="true" />
              </button>
            ))}
          </div>
          <label className="mt-1.5 flex h-(--control) shrink-0 items-center gap-2 rounded-md bg-track px-2 text-muted focus-within:outline-2 focus-within:outline-accent">
            <PencilIcon className="size-3 shrink-0" aria-hidden="true" />
            <input
              value={answer.own}
              maxLength={MAX_QUESTION}
              placeholder={ask.ownAnswer}
              aria-label={ask.ownAnswer}
              className="min-w-0 flex-1 bg-transparent text-xs text-ink outline-none placeholder:text-muted pointer-coarse:text-base"
              onChange={({ target }) => change({ picked: several ? answer.picked : [], own: target.value })}
            />
          </label>
          <div className="mt-1.5 flex shrink-0 gap-0.5">
            {back}
            <button type="button" className="control px-2 text-xs" onClick={() => go(null)}>{ask.skip}</button>
            <span className="flex-1" />
            <button type="button" className="primary text-xs" disabled={words.length === 0} onClick={() => go(words)}>
              {!isLast ? <>{ask.next}<ArrowRightIcon className="size-3" aria-hidden="true" /></> : several && words.length > 0 ? ask.answerWith(words.length) : ask.answer}
            </button>
          </div>
        </>
      )}
    </Card>
  )
}

type CardProps = {
  ref?: Ref<HTMLDivElement>
  icon: ReactNode
  title: string
  question: string
  /** Another number is another question in the same card. */
  step?: number
  /** Gives true when it used the key. */
  onKey?: (event: KeyboardEvent, isWriting: boolean) => boolean
  onStop: () => void
  children: ReactNode
}

function Card({ ref, icon, title, question, step = 0, onKey, onStop, children }: CardProps) {
  const { ask } = useI18n().t
  const box = useRef<HTMLDivElement>(null)
  // The question field is still there while this is drawn the first time. Someone who works on the drawing keeps the keyboard.
  const [wasInUse] = useState(() => document.activeElement?.closest('[data-ask]') != null)
  const calmUntil = useRef(0)
  const waitForCalm = () => {
    calmUntil.current = performance.now() + CALM_MS
  }
  const isCalm = () => performance.now() >= calmUntil.current
  useEffect(waitForCalm, [step])
  useEffect(() => (wasInUse && box.current ? takeKeyboard(box.current) : undefined), [wasInUse])
  // The button that was pressed may be gone with the question before.
  const previousStep = useRef(step)
  useEffect(() => {
    if (step !== previousStep.current) box.current?.focus({ preventScroll: true })
    previousStep.current = step
  }, [step])

  const onKeyDown = (event: KeyboardEvent) => {
    if (isComposing(event) || event.metaKey || event.ctrlKey || event.altKey) return
    // Letters would start a command on the drawing.
    event.stopPropagation()
    if (event.key === 'Escape') {
      onStop()
      return
    }
    const isWriting = event.target instanceof HTMLInputElement
    const isOnButton = event.target instanceof HTMLButtonElement
    // The browser presses the button. On a choice that is picked already, Enter goes on.
    if (event.repeat || (event.key === 'Enter' && isOnButton && !(event.target as Element).matches('.choice[aria-checked="true"]'))) return
    if (isCalm() && onKey?.(event, isWriting)) event.preventDefault()
    // They are still writing what they wrote before this came.
    else if (!isWriting && !isOnButton && event.key.length === 1) waitForCalm()
  }
  return (
    <div
      ref={joinRefs(box, ref)}
      role="group"
      aria-label={`${title}: ${question}`}
      tabIndex={-1}
      data-ask
      data-keeps-keys
      className="rise flex min-h-0 flex-col overflow-y-auto rounded-xl bg-raised p-1.5 shadow-[inset_0_0_0_1px_var(--line)] outline-none"
      onKeyDown={onKeyDown}
    >
      <div className="flex shrink-0 items-center gap-1.5 pl-1.5 text-xs text-accent-ink">
        <span aria-hidden="true">{icon}</span>
        <span className="flex-1">{title}</span>
        <IconButton label={ask.stop} onClick={onStop}><SquareIcon className="size-3 fill-current" /></IconButton>
      </div>
      <div key={step} onClickCapture={(event) => !isCalm() && event.stopPropagation()} className={`flex min-h-0 flex-col ${step > 0 ? 'rise' : ''}`}>
        <p className="shrink-0 px-1.5 pb-2 font-semibold break-words text-ink">{question}</p>
        {children}
      </div>
    </div>
  )
}
