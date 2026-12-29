import { useEffect, useEffectEvent, useRef, useState, type DragEvent, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { SparklesIcon, XIcon } from 'lucide-react'
import { ANTHROPIC } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { ApiError } from '../../lib/api'
import { IconButton } from '../../ui/Buttons'
import { fluidHeight } from '../../ui/fluidHeight'
import { ScrollArea } from '../../ui/ScrollArea'
import { Problem } from '../../ui/Status'
import { BarMotion } from './BarMotion'
import { Composer } from './Composer'
import { Conversation } from './Conversation'
import { FileTray } from './FileRow'
import { QuestionBar } from './QuestionBar'
import { RequestCard, type Progress } from './RequestCard'
import { RestBar } from './RestBar'
import { keepPress } from './keepPress'
import { takeLostKeyboard } from './keyboard'
import { withMentions, type Mention } from './mentions'
import { modelChoice } from './modelChoice'
import { Notice, SetUp } from './SetUp'
import { useChat, type About } from './useChat'
import { useFiles } from './useFiles'
import { useSettings } from './useSettings'
import type { SigningIn } from './useSignIn'
import { useStatus } from './useStatus'

type Props = {
  about: About
  changing: boolean
  /** The chat is open in the panel. Without it, only the bar on the drawing is there. */
  inPanel: boolean
  /** The place for the chat in the panel. The bar on the drawing is where this component is. */
  panel: HTMLElement | null
  /** The bar on the drawing is in use. */
  wide: boolean
  first?: DOMRect
  signIn: SigningIn
  onWide: (wide: boolean) => void
  onOpen: () => void
  onClose: () => void
  onProblem: (error: unknown) => void
}

/** A drawing that is dropped on the chat opens, as anywhere else on the page. */
const OPENS = /\.(?:dwg|dxf)$/i

/** The chat with an AI about the open drawing. It starts in the bar on the drawing, and goes on in the panel. Loaded with the first click on the bar. */
export default function Ask({ about, changing, inPanel, panel, wide, first, signIn, onWide, onOpen, onClose, onProblem }: Props) {
  const { t } = useI18n()
  const { ask } = t
  const status = useStatus()
  const { settings, isPending, change } = useSettings(onProblem)
  const [draft, setDraft] = useState('')
  const [mentions, setMentions] = useState<Mention[]>([])
  const files = useFiles()
  const [progress, setProgress] = useState<Progress>()
  const [isOver, setIsOver] = useState(false)
  const picker = useRef<HTMLInputElement>(null)
  const choice = modelChoice(status.data ?? { state: 'missing' }, settings, change)
  // Another service is another question.
  const service = status.data?.runsOn ?? ANTHROPIC
  const isReady = status.data?.state === 'ready' && settings.agreed.includes(service)
  const canSend = isReady && !status.isPlaceholderData && !status.isError
  const chat = useChat({
    service: canSend ? service : undefined,
    about, changing, shown: inPanel || wide, model: choice.model?.id, effort: choice.effort, search: choice.search,
  })
  const { messages, running, request } = chat
  const bar = useRef<HTMLDivElement>(null)
  const question = useRef<HTMLParagraphElement>(null)
  const dock = useRef<HTMLDivElement>(null)

  const last = messages.at(-1)
  const [before, setBefore] = useState({ running, inPanel })
  const [unseen, setUnseen] = useState(false)
  if (before.running !== running || before.inPanel !== inPanel) {
    setBefore({ running, inPanel })
    setUnseen(!inPanel && (unseen || (before.running && last?.state !== 'stopped')) && !running)
  }

  const isDockOpen = wide && !inPanel
  /** What is written stays in sight. Only an empty bar gets small by itself. */
  const isEmpty = draft.trim() === '' && mentions.length === 0 && files.all.length === 0
  const leave = useEffectEvent((event: Event) => {
    const { target } = event
    if (!(target instanceof Element) || !target.isConnected || dock.current?.contains(target)) return
    // The first click on the drawing only leaves the question. It must not select or draw something by accident.
    const isInUse = isEmpty || dock.current?.contains(document.activeElement)
    if (event instanceof PointerEvent && event.button === 0 && isInUse && target.closest('[data-viewer]')) keepPress(event)
    if (isEmpty) onWide(false)
  })
  useEffect(() => {
    if (!isDockOpen) return
    const elsewhere = (event: Event) => leave(event)
    document.addEventListener('pointerdown', elsewhere, true)
    document.addEventListener('focusin', elsewhere)
    return () => {
      document.removeEventListener('pointerdown', elsewhere, true)
      document.removeEventListener('focusin', elsewhere)
    }
  }, [isDockOpen])

  const retry = () => void status.refetch()
  /** What has to be done before the first question. */
  const todo: ReactNode =
    status.isError ? <Problem error={status.error} onRetry={retry} />
    : !status.data || status.isPlaceholderData || isPending || isReady ? null
    : status.data.state !== 'ready' ? <SetUp state={status.data.state} signIn={signIn} checking={status.isFetching} onCheck={retry} />
    : (
      <Notice
        service={service}
        pays={status.data.pays}
        onAgree={() => {
          change({ agree: service })
          bar.current?.querySelector('textarea')?.focus()
        }}
      />
    )

  // The account or service can change while the page is open.
  const code = last?.problem instanceof ApiError ? last.problem.code : undefined
  const { refetch } = status
  useEffect(() => {
    if (code === 'AI_SIGNED_OUT' || code === 'AI_OTHER_SERVICE') void refetch()
  }, [code, refetch])
  // The button that was pressed is gone, and the question is next.
  useEffect(() => {
    // In the panel, a finger would bring up the keyboard over the answer.
    const isInUse = isDockOpen || (inPanel && window.matchMedia('(pointer: fine)').matches)
    if (isInUse && !signIn.way) takeLostKeyboard(bar.current?.querySelector('textarea') ?? null)
  }, [isDockOpen, inPanel, signIn.way])

  const send = () => {
    chat.send(withMentions(draft, mentions, ask), files.all)
    files.clear()
    setDraft('')
    setMentions([])
    onWide(false)
    onOpen()
  }
  const exampleButtons = Object.values(ask.questions).slice(0, 3).map((example) => (
    <button key={example} type="button" className="card px-2.5 py-1.5 text-left" onClick={() => chat.send(example)}>{example}</button>
  ))
  const addFiles = (added: File[]) => {
    files.add(added)
    // The next letters are about them. A question of the AI keeps the keyboard.
    if (window.matchMedia('(pointer: fine)').matches) bar.current?.querySelector('textarea')?.focus({ preventScroll: true })
  }
  const drop = {
    'data-takes-files': '',
    onDragOver: ({ dataTransfer }: DragEvent) => dataTransfer.types.includes('Files') && setIsOver(true),
    onDragLeave: ({ currentTarget, relatedTarget }: DragEvent) => !currentTarget.contains(relatedTarget as Node | null) && setIsOver(false),
    onDrop: (event: DragEvent) => {
      setIsOver(false)
      const dropped = [...event.dataTransfer.files]
      if (OPENS.test(dropped[0]?.name ?? '')) return
      event.preventDefault()
      event.stopPropagation()
      addFiles(dropped)
    },
  }
  const composer = (
    <Composer
      ref={bar}
      floats={!inPanel}
      docId={about.docId}
      layout={about.layout}
      draft={draft}
      onDraft={setDraft}
      mentions={mentions}
      onMentions={setMentions}
      files={files}
      onPickFiles={() => picker.current?.click()}
      isOver={isOver}
      choice={choice}
      running={running}
      ready={isReady}
      canSend={canSend}
      asked={messages.length > 0}
      selected={about.selected.length}
      onSend={send}
      onStop={chat.stop}
      onNew={messages.length > 0 ? chat.startNew : undefined}
      onLeave={inPanel ? onClose : () => onWide(false)}
    />
  )
  const step = last?.parts.at(-1)
  const doing = running ? (step?.type === 'step' && step.state === 'running' ? (step.step.title ?? ask.steps[step.step.tool]) : ask.thinking) : null

  const waiting = request && (request.kind === 'search' ? ask.maySearch : request.questions[progress?.id === request.id ? progress.index : 0]?.question)
  const toAnswer = () => {
    onWide(false)
    onOpen()
  }

  return (
    <>
      {/* Not in the question field: that goes away when the AI asks something, and the window of the system may still be open. */}
      <input
        ref={picker}
        type="file"
        multiple
        hidden
        onChange={({ target }) => {
          addFiles([...(target.files ?? [])])
          target.value = ''
        }}
      />
      {!inPanel && (wide ? (
        <div ref={dock} {...drop} className="flex max-w-full flex-col items-center gap-2">
          {todo && <div ref={fluidHeight} data-keeps-keys onKeyDown={({ key }) => key === 'Escape' && onWide(false)} className="floating pop flex max-h-80 w-120 max-w-full flex-col items-start gap-2 overflow-y-auto rounded-xl p-3">{todo}</div>}
          {waiting && <QuestionBar question={waiting} onAnswer={toAnswer} />}
          {composer}
        </div>
      ) : waiting ? <QuestionBar ref={bar} question={waiting} onAnswer={toAnswer} /> : (
        <RestBar
          ref={bar}
          selected={about.selected.length}
          draft={draft || (files.all.length > 0 ? ask.aboutFiles : '')}
          doing={doing}
          unseen={unseen ? (last?.state === 'failed' ? 'failed' : 'ready') : undefined}
          onOpen={() => onWide(true)}
          onStop={chat.stop}
          onChat={messages.length > 0 ? onOpen : undefined}
        />
      ))}
      {panel && createPortal(
        <div {...drop} className="flex min-h-0 flex-1 flex-col">
          <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line pr-2 pl-4">
            <SparklesIcon className="size-3.5 text-accent-ink" aria-hidden="true" />
            <h2 className="flex-1 font-semibold text-ink">{ask.open}</h2>
            <IconButton label={ask.close} onClick={onClose}><XIcon className="size-3.5" /></IconButton>
          </div>
          {todo || messages.length === 0 ? (
            <ScrollArea className="flex min-h-0 flex-1 flex-col items-start gap-2 p-4">
              {todo ?? <><p className="mb-1 text-muted">{ask.intro}</p>{exampleButtons}</>}
            </ScrollArea>
          ) : (
            <Conversation messages={messages} lastQuestion={question} onAgain={chat.again} pays={status.data?.pays === 'use'} />
          )}
          {inPanel && (
            <div ref={fluidHeight} className="flex min-h-0 flex-col justify-end p-2 pt-1">
              <p role="status" className="sr-only">{waiting && `${ask.aiAsks}: ${waiting}`}</p>
              {request && <FileTray className="shrink-0 pb-1.5" files={files} />}
              {request ? (
                <RequestCard
                  key={request.id}
                  ref={bar}
                  request={request}
                  progress={progress}
                  onProgress={setProgress}
                  onReply={(reply) => void chat.reply(request.id, reply).catch(onProblem)}
                  onStop={chat.stop}
                />
              ) : composer}
            </div>
          )}
        </div>,
        panel,
      )}
      <BarMotion bar={bar} question={question} place={inPanel ? 'panel' : 'dock'} wide={wide} asked={messages.length} first={first} />
    </>
  )
}
