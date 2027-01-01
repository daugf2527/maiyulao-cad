import { useEffect, useEffectEvent, useImperativeHandle, useRef, useState, type ReactNode, type Ref } from 'react'
import { createPortal } from 'react-dom'
import { SparklesIcon, XIcon } from 'lucide-react'
import { ANTHROPIC, type Shown } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { ApiError } from '../../lib/api'
import type { DraftNews } from '../../lib/types'
import { IconButton } from '../../ui/Buttons'
import { fluidHeight } from '../../ui/fluidSize'
import { ScrollArea } from '../../ui/ScrollArea'
import { Problem } from '../../ui/Status'
import { BarMotion } from './BarMotion'
import { Composer } from './Composer'
import { Conversation } from './Conversation'
import { FileTray } from './FileRow'
import { QuestionBar } from './QuestionBar'
import { RequestCard, type Progress } from './RequestCard'
import { RestBar } from './RestBar'
import { takeLostKeyboard } from './keyboard'
import { withMentions, type Mention } from './mentions'
import { modelChoice } from './modelChoice'
import { Notice, SetUp } from './SetUp'
import type { About } from './messages'
import { useChat } from './useChat'
import { useDrop } from './useDrop'
import { useEdit } from './useEdit'
import { useFiles } from './useFiles'
import { useLeaveDock } from './useLeaveDock'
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
  /** The AI points at something in the drawing. */
  onFollow: (shown: Shown, turn: string) => void
  onStart: (turn: string) => void
  /** The person wants to see it again. */
  onShow: (shown: Shown) => void
  onProblem: (error: unknown) => void
  onDraft: (news: DraftNews) => void
  /** What the AI drew waits for the person. The next question comes after that. */
  undecided?: { onKeep: () => void }
  /** A new question or a new chat throws away what the AI drew or draws. Says why not, and returns false, when that is not decided. */
  maySend: () => boolean
  /** What the AI does now, in a few words. */
  onDoing: (doing: string | null) => void
  /** Escape for what the AI draws. False when there is nothing of it. */
  onEscape: () => boolean
  /** The bar of the draft says what the AI does, and has Stop. */
  isDrawing: boolean
  ref?: Ref<AskHandle>
}
/** For the rest of the page. */
export type AskHandle = { stop: () => void }

const isOutdated = (problem: unknown) => problem instanceof ApiError && ['AI_SIGNED_OUT', 'AI_OTHER_SERVICE'].includes(problem.code)

/** The chat with an AI about the open drawing. It starts in the bar on the drawing, and goes on in the panel. Loaded with the first click on the bar. */
export default function Ask({ about, changing, inPanel, panel, wide, first, signIn, onWide, onOpen, onClose, onFollow, onStart, onShow, onProblem, onDraft, onDoing, onEscape, isDrawing, undecided, maySend, ref }: Props) {
  const { t } = useI18n()
  const { ask } = t
  const status = useStatus()
  const { settings, isPending, change } = useSettings(onProblem)
  const [draft, setDraft] = useState('')
  const [mentions, setMentions] = useState<Mention[]>([])
  const files = useFiles()
  const edit = useEdit()
  const [progress, setProgress] = useState<Progress>()
  const picker = useRef<HTMLInputElement>(null)
  const choice = modelChoice(status.data ?? { state: 'missing' }, settings, change)
  // Another service is another question.
  const service = status.data?.runsOn ?? ANTHROPIC
  const isReady = status.data?.state === 'ready' && settings.agreed.includes(service)
  const canSend = isReady && !status.isPlaceholderData && !status.isError
  const chat = useChat({
    service: canSend ? service : undefined,
    about, changing, shown: inPanel || wide, model: choice.model?.id, effort: choice.effort, search: choice.search, onFollow, onStart, onDraft,
    onUndone: (message) => {
      const { isEdited, problem } = message
      if (isOutdated(problem)) void status.refetch()
      if (isEdited) edit.start(message, true)
      else if (problem) onProblem(problem)
    },
  })
  const { messages, running, request } = chat
  useImperativeHandle(ref, () => ({ stop: chat.stop }))
  const bar = useRef<HTMLDivElement>(null)
  const question = useRef<HTMLParagraphElement>(null)
  const dock = useRef<HTMLDivElement>(null)

  const last = messages.at(-1)
  const [before, setBefore] = useState({ running, inPanel })
  const [unseen, setUnseen] = useState(false)
  if (before.running !== running || before.inPanel !== inPanel) {
    setBefore({ running, inPanel })
    setUnseen(!inPanel && (unseen || (before.running && chat.outcome !== 'stopped')) && !running)
  }

  const isDockOpen = wide && !inPanel
  /** What is written stays in sight. Only an empty bar gets small by itself. */
  const isEmpty = draft.trim() === '' && mentions.length === 0 && files.all.length === 0
  useLeaveDock(dock, isDockOpen, isEmpty, () => onWide(false))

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
  const { refetch } = status
  useEffect(() => {
    if (isOutdated(last?.problem)) void refetch()
  }, [last?.problem, refetch])
  // The button that was pressed is gone, and the question is next.
  useEffect(() => {
    // In the panel, a finger would bring up the keyboard over the answer.
    const isInUse = isDockOpen || (inPanel && window.matchMedia('(pointer: fine)').matches)
    if (isInUse && !signIn.way) takeLostKeyboard(bar.current?.querySelector('textarea') ?? null)
  }, [isDockOpen, inPanel, signIn.way])

  const send = () => {
    if (!maySend()) return
    chat.send({ question: withMentions(draft.trim(), mentions, ask), text: draft.trim(), mentions, files: files.all })
    files.set([])
    setDraft('')
    setMentions([])
    onWide(false)
    onOpen()
  }
  const exampleButtons = Object.values(ask.questions).slice(0, 3).map((example) => (
    <button key={example} type="button" className="card px-2.5 py-1.5 text-left" onClick={() => chat.send({ question: example, text: example, mentions: [], files: [] })}>{example}</button>
  ))
  /** The next letters are for the question. A finger would only bring up the keyboard, and a question of the AI keeps it. */
  const toQuestion = () => {
    if (window.matchMedia('(pointer: fine)').matches) bar.current?.querySelector('textarea')?.focus({ preventScroll: true })
  }
  const addFiles = (added: File[]) => {
    files.add(added)
    toQuestion()
  }
  const sendEdit = () => {
    if (!edit.open) return
    if (!maySend()) return
    const { id, mentions: kept } = edit.open
    const text = edit.open.text.trim()
    chat.edit(id, { question: withMentions(text, kept, ask), text, mentions: kept, files: edit.files.all })
    edit.close()
    toQuestion()
  }
  const { isOver, drop } = useDrop(addFiles)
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
      undecided={undecided}
      onEscape={onEscape}
      onNew={messages.length > 0 ? () => {
        if (!maySend()) return
        edit.close()
        chat.startNew()
      } : undefined}
      onLeave={inPanel ? onClose : () => onWide(false)}
    />
  )
  const step = last?.parts.at(-1)
  const doing = running ? (step?.type === 'step' && step.state === 'running' ? (step.step.title ?? ask.steps[step.step.tool]) : ask.thinking) : null
  const tellDoing = useEffectEvent(onDoing)
  useEffect(() => tellDoing(doing), [doing])
  useEffect(() => () => tellDoing(null), [])

  const waiting = request && (request.kind === 'search' ? ask.maySearch : request.kind === 'more' ? ask.mayDraw : request.questions[progress?.id === request.id ? progress.index : 0]?.question)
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
          doing={isDrawing ? null : doing}
          unseen={unseen ? (chat.outcome === 'failed' ? 'failed' : 'ready') : undefined}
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
            <Conversation
              messages={messages}
              lastQuestion={question}
              edit={edit}
              isBusy={running}
              canSend={canSend}
              onEdit={sendEdit}
              onShow={onShow}
              onAgain={(id) => {
                if (!maySend()) return
                chat.again(id)
                toQuestion()
              }}
              pays={status.data?.pays === 'use'}
            />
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
