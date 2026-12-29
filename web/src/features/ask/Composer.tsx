import { createElement, useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode, type Ref } from 'react'
import { AtSignIcon, BoxIcon, ChevronDownIcon, GlobeIcon, LayersIcon, PaperclipIcon, PlusIcon, SlashIcon, SquarePenIcon, UploadIcon, XIcon } from 'lucide-react'
import { MAX_QUESTION } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { count, lookUp } from '../../lib/format'
import { IconButton } from '../../ui/Buttons'
import { fluidHeight } from '../../ui/fluidHeight'
import { joinRefs } from '../../ui/joinRefs'
import { tip } from '../../ui/tip'
import { EffortSlider } from './EffortSlider'
import { FileTray } from './FileRow'
import { Glow } from './Glow'
import { takeKeyboard } from './keyboard'
import { isSame, MAX_MENTIONS, withMentions, type Mention } from './mentions'
import { PickList, type PickItem } from './PickList'
import { SendButton } from './SendButton'
import { matching, optionId, typedBefore, withQuestion } from './typed'
import type { ModelChoice } from './modelChoice'
import type { Files } from './useFiles'
import { useExample } from './useExample'
import { useNames } from './useNames'
import { pastesFiles } from './readFile'

const MAX_HEIGHT = 140
const MAX_ROWS = 60
const TAB = 'Tab'
const ICON = 'size-3.5'
const KIND_ICONS = { layer: LayersIcon, block: BoxIcon }

type Opened = 'more' | 'model' | 'effort' | 'questions' | 'names'

type Props = {
  ref: Ref<HTMLDivElement>
  /** On the drawing it floats, and in the chat it is a part of the panel. */
  floats: boolean
  docId: string
  layout: string
  draft: string
  onDraft: (draft: string) => void
  mentions: Mention[]
  onMentions: (mentions: Mention[]) => void
  files: Files
  /** Opens the window of the system to choose files. */
  onPickFiles: () => void
  /** The person drags files over the chat now. */
  isOver: boolean
  choice: ModelChoice
  running: boolean
  /** False while the person has not agreed yet, or there is no AI. */
  ready: boolean
  /** It takes a moment to be sure that the AI is still there. */
  canSend: boolean
  /** The chat has begun, so the next question is a follow-up. */
  asked: boolean
  selected: number
  onSend: () => void
  onStop: () => void
  onNew?: () => void
  /** Escape, when there is nothing to stop. */
  onLeave: () => void
}

/** Where the person writes a question, with everything that they can set for it. */
export function Composer({
  ref, floats, docId, layout, draft, onDraft, mentions, onMentions, files, onPickFiles, isOver, choice, running, ready, canSend, asked, selected, onSend, onStop, onNew, onLeave,
}: Props) {
  const { ask } = useI18n().t
  const { models, model, effort, search } = choice
  const listId = useId()
  const root = useRef<HTMLDivElement>(null)
  const box = useRef<HTMLTextAreaElement>(null)
  // When a question goes away by itself, leave the keyboard with whoever was using it.
  const [takeFocus] = useState(() => {
    const card = document.querySelector('[data-ask][role="group"]')
    return !card || card.contains(document.activeElement)
  })
  const [focused, setFocused] = useState(false)
  const [cursor, setCursor] = useState(draft.length)
  /** The list of a button, and how far to the right that button is. */
  const [opened, setOpened] = useState<{ list: Opened; x: number } | null>(null)
  /** Escape put the list of this text away. */
  const [dismissed, setDismissed] = useState<string | null>(null)
  const [active, setActive] = useState(0)

  const typed = opened || dismissed === draft ? null : typedBefore(draft, cursor)
  const list = opened?.list ?? typed?.list ?? null
  const query = typed?.query ?? ''
  const { names, loading } = useNames(docId, layout, list === 'names')

  useLayoutEffect(() => {
    if (!box.current) return
    box.current.style.height = '0'
    box.current.style.height = `${Math.min(MAX_HEIGHT, window.innerHeight / 6, box.current.scrollHeight)}px`
  }, [draft])
  useEffect(() => {
    // In the chat, a finger would only bring up the keyboard over the answer.
    if (!takeFocus || (!floats && !window.matchMedia('(pointer: fine)').matches)) return
    const field = box.current
    if (!field) return
    return takeKeyboard(field, () => field.setSelectionRange(field.value.length, field.value.length))
  }, [floats, takeFocus])
  useEffect(() => {
    if (!opened) return
    const elsewhere = ({ target }: Event) => target instanceof Node && !root.current?.contains(target) && setOpened(null)
    document.addEventListener('pointerdown', elsewhere, true)
    return () => document.removeEventListener('pointerdown', elsewhere, true)
  }, [opened])

  /** The next letters belong to the question. A finger would only bring up the keyboard over the answer. */
  const backToText = () => {
    if (window.matchMedia('(pointer: fine)').matches) box.current?.focus({ preventScroll: true })
  }
  const open = (next: Opened, x = opened?.x ?? 0) => {
    setOpened(opened?.list === next ? null : { list: next, x })
    setActive(next === 'model' ? Math.max(0, models.findIndex(({ id }) => id === model?.id)) : 0)
  }
  const write = (text: string) => {
    onDraft(text)
    setCursor(text.length)
  }
  const mention = (one: Mention) => {
    if (typed) {
      const field = box.current
      const rest = draft.slice(0, typed.from) + draft.slice(cursor)
      onDraft(rest)
      setCursor(typed.from)
      // After the new text is in the field.
      requestAnimationFrame(() => field?.setSelectionRange(typed.from, typed.from))
    }
    onMentions([...mentions, one])
  }

  const example = useExample(Object.values(ask.questions), floats && ready && !asked && selected === 0 && files.all.length === 0 && draft === '')

  const items = ((): PickItem[] => {
    if (list === 'model') {
      return models.map(({ id, name, isOlder }) => ({ id, name, note: isOlder ? ask.older : undefined, checked: id === model?.id, pick: () => choice.change({ model: id }) }))
    }
    if (list === 'questions') {
      const all = Object.entries(ask.questions).map(([name, question]) => ({
        id: name, name: `/${name}`, note: question, pick: () => write(withQuestion(draft, typed, cursor, question)),
      }))
      return matching(all, query, MAX_ROWS)
    }
    if (list === 'names') {
      const left = mentions.length < MAX_MENTIONS ? names.filter((one) => !mentions.some((other) => isSame(one, other))) : []
      return matching(left, query, MAX_ROWS).map((one) => ({
        id: `${one.kind} ${one.name}`,
        name: one.name,
        icon: createElement(KIND_ICONS[one.kind], { className: ICON }),
        note: `${ask.kinds[one.kind]} ${count(one.count ?? 0)}`,
        pick: () => mention({ kind: one.kind, name: one.name }),
      }))
    }
    if (list !== 'more') return []
    return [
      { id: 'files', name: ask.addFiles, icon: <PaperclipIcon className={ICON} />, note: ask.fileKinds, pick: () => onPickFiles() },
      { id: 'names', name: ask.addNames, icon: <AtSignIcon className={ICON} />, note: '@', pick: () => open('names') },
      { id: 'questions', name: ask.addQuestion, icon: <SlashIcon className={ICON} />, note: '/', pick: () => open('questions') },
      { id: 'search', name: ask.steps.search, icon: <GlobeIcon className={ICON} />, checked: search, pick: () => choice.change({ search: !search }) },
      ...(onNew ? [{ id: 'new', name: ask.startNew, icon: <SquarePenIcon className={ICON} />, pick: onNew }] : []),
    ]
  })()
  const row = Math.min(active, items.length - 1)
  const pick = (item: PickItem) => {
    setOpened(null)
    setActive(0)
    item.pick()
    backToText()
  }

  const isComplete = canSend && !running && !files.isReading && draft.trim() !== '' && withMentions(draft, mentions, ask).length <= MAX_QUESTION
  const atMost = effort !== undefined && effort === model?.efforts.at(-1)
  const effortName = effort ? (lookUp(ask.efforts, effort) ?? effort) : ask.defaultEffort

  const onKeyDown = (event: KeyboardEvent) => {
    // Enter and Escape first belong to the Chinese input. Safari only tells so with the old key code.
    if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return
    const { key } = event
    if (key === 'Escape') {
      event.stopPropagation()
      if (opened) setOpened(null)
      else if (list) setDismissed(draft)
      else (running ? onStop : onLeave)()
      return
    }
    if (list && list !== 'effort' && items.length > 0) {
      const step = key === 'ArrowDown' ? 1 : key === 'ArrowUp' ? -1 : 0
      if (step) setActive((row + step + items.length) % items.length)
      else if (key === 'Enter' || (key === 'Tab' && !event.shiftKey)) pick(items[row]!)
      else return
      event.preventDefault()
      return
    }
    if (key === 'Tab' && !event.shiftKey && example && event.target === box.current) {
      event.preventDefault()
      write(example)
      return
    }
    if (key !== 'Enter' || event.shiftKey || event.target !== box.current) return
    event.preventDefault()
    if (isComplete) onSend()
  }

  /** A list of a button opens just above that button, and the list of a sign above the text, so it never covers what is written. */
  const place: CSSProperties = opened
    ? { '--menu': list === 'names' || list === 'questions' ? '24rem' : '15rem', '--x': `${opened.x}px`, bottom: 'calc(var(--control) + 10px)' } as CSSProperties
    : { '--menu': '24rem', '--x': '0px', bottom: 'calc(100% + 6px)' } as CSSProperties
  const opener = (name: Opened) => ({
    'aria-haspopup': name === 'effort' ? 'dialog' as const : 'listbox' as const,
    'aria-expanded': opened?.list === name,
    onClick: (event: { currentTarget: HTMLElement }) => open(name, event.currentTarget.offsetLeft),
  })
  const hasList = list !== null && list !== 'effort'

  return (
    <div
      ref={joinRefs(root, ref)}
      data-bar={floats ? '' : undefined}
      data-keeps-keys
      data-ask
      className={`relative rounded-xl bg-raised has-[textarea:focus-visible]:outline-2 has-[textarea:focus-visible]:outline-accent ${floats ? 'floating w-120 max-w-full @min-[60rem]:max-w-[calc(100cqw-14*var(--control)-7.5rem)]' : 'w-full shadow-[inset_0_0_0_1px_var(--line)]'}`}
      onKeyDown={onKeyDown}
      onFocus={() => setFocused(true)}
      onBlur={(event) => !event.currentTarget.contains(event.relatedTarget) && setFocused(false)}
      onMouseDown={(event) => {
        // The keyboard stays in the question. The slider needs the pointer itself.
        if (event.target !== box.current && !(event.target instanceof HTMLInputElement)) event.preventDefault()
      }}
      // Or it comes to the question, from wherever it was.
      onClick={() => !root.current?.contains(document.activeElement) && backToText()}
    >
      <Glow on={atMost} moving={focused || running} text={draft} />
      {isOver && (
        <div className="pointer-events-none absolute inset-0 z-10 flex items-center justify-center gap-2 rounded-xl bg-raised font-medium text-accent-ink">
          <span className="absolute inset-0 rounded-xl bg-accent-soft shadow-[inset_0_0_0_1px_var(--accent)]" />
          <UploadIcon className="relative size-3.5" aria-hidden="true" /><span className="relative">{ask.dropFiles}</span>
        </div>
      )}
      <div ref={fluidHeight} className="relative">
        <FileTray className="px-1.5 pt-1.5" files={files} onRemoved={backToText} />
        {(mentions.length > 0 || search) && (
          <div className="flex flex-wrap gap-1 px-1.5 pt-1.5">
            {mentions.map((one) => (
              <Chip
                key={`${one.kind} ${one.name}`}
                icon={createElement(KIND_ICONS[one.kind], { className: 'size-3' })}
                name={one.name}
                remove={ask.remove(one.name)}
                onRemove={() => {
                  onMentions(mentions.filter((other) => other !== one))
                  backToText()
                }}
              />
            ))}
            {search && <Chip icon={<GlobeIcon className="size-3" />} name={ask.steps.search} hint={ask.searchOn} remove={ask.remove(ask.steps.search)} onRemove={() => {
              choice.change({ search: false })
              backToText()
            }} />}
          </div>
        )}
      </div>
      <div className="relative">
        <textarea
          ref={box}
          rows={1}
          value={draft}
          maxLength={MAX_QUESTION}
          placeholder={example ? undefined : files.all.length > 0 ? ask.aboutFiles : selected > 0 ? ask.aboutSelected(selected) : asked ? ask.followUp : ask.placeholder}
          role="combobox"
          aria-label={ask.placeholder}
          aria-autocomplete="list"
          aria-expanded={hasList}
          aria-controls={hasList ? listId : undefined}
          aria-activedescendant={hasList && row >= 0 ? optionId(listId, row) : undefined}
          // Smaller letters make Safari on a phone zoom in.
          className="relative block min-h-12 w-full resize-none bg-transparent px-3 pt-2.5 pb-2 text-ink outline-none placeholder:text-muted pointer-coarse:text-base"
          onChange={(event) => {
            onDraft(event.target.value)
            setCursor(event.target.selectionStart)
            setOpened(null)
            setDismissed(null)
            setActive(0)
          }}
          onPaste={(event) => {
            const { clipboardData } = event
            if (!pastesFiles(clipboardData.files, clipboardData.getData('text/plain'))) return
            event.preventDefault()
            files.add([...clipboardData.files])
          }}
          onSelect={(event) => setCursor(event.currentTarget.selectionStart)}
          onPointerDown={() => setOpened(null)}
        />
        {example && (
          <div className="pointer-events-none absolute inset-x-0 top-0 flex items-start gap-2 pt-2.5 pr-2 pl-3">
            <span key={example} className="rise min-w-0 flex-1 text-muted pointer-coarse:text-base" aria-hidden="true">{example}</span>
            <button type="button" className="pointer-events-auto rounded border border-line px-1.5 font-mono text-[11px] text-muted hover:text-ink" aria-label={ask.useExample(example)} {...tip(ask.useExample(example))} onClick={() => write(example)}>{TAB}</button>
          </div>
        )}
      </div>
      <div className="prompt-tools relative flex items-center gap-0.5 p-1">
        <IconButton label={ask.more} className="turns" {...opener('more')}><PlusIcon className="size-4" /></IconButton>
        {model && (
          <button type="button" className="control turns prompt-pick text-xs" aria-label={`${ask.model}: ${model.name}`} {...tip(ask.model)} {...opener('model')}>
            <span className="truncate">{model.name}</span>
            <ChevronDownIcon className="size-3 shrink-0" aria-hidden="true" />
          </button>
        )}
        {model && model.efforts.length > 0 && (
          <button type="button" className="control turns prompt-pick text-xs" aria-label={`${ask.effort}: ${effortName}`} {...tip(ask.effort)} {...opener('effort')}>
            <span className="truncate">{effortName}</span>
          </button>
        )}
        <span className="flex-1" />
        <SendButton running={running} ready={isComplete} onSend={onSend} onStop={onStop} />
      </div>
      {list === 'effort' && model && <EffortSlider id={listId} efforts={model.efforts} effort={effort} onChange={(next) => choice.change({ effort: next ?? null })} place={place} />}
      {hasList && (
        <PickList
          id={listId}
          label={{ more: ask.more, model: ask.model, questions: ask.addQuestion, names: ask.addNames }[list]}
          items={items.map((item) => ({ ...item, pick: () => pick(item) }))}
          active={row}
          onActive={setActive}
          empty={list === 'names' && loading ? ask.loadingNames : ask.nothingFound}
          place={place}
        />
      )}
    </div>
  )
}

function Chip({ icon, name, hint = name, remove, onRemove }: { icon: ReactNode; name: string; hint?: string; remove: string; onRemove: () => void }) {
  return (
    <span className="pop flex h-(--control) max-w-full items-center gap-1.5 rounded-lg bg-(--press) pr-1 pl-2 text-xs text-body">
      <span className="shrink-0 text-muted" aria-hidden="true">{icon}</span>
      <span {...tip(hint)} className="max-w-36 truncate">{name}</span>
      <button type="button" aria-label={remove} className="grid size-4.5 shrink-0 place-items-center rounded text-muted hover:bg-(--hover) hover:text-ink" onClick={onRemove}><XIcon className="size-3" /></button>
    </span>
  )
}
