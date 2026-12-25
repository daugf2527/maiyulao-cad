import type { Ref } from 'react'
import { ArrowUpIcon, LoaderCircleIcon, MessageCircleQuestionMarkIcon, MessagesSquareIcon, SparklesIcon, SquareIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { ASK_KEY } from '../../lib/platform'
import { IconButton } from '../../ui/Buttons'

type Props = {
  ref?: Ref<HTMLDivElement>
  selected: number
  draft?: string
  /** What the AI does now, while the chat is closed. */
  doing?: string | null
  /** What the AI wants to know. It waits until the person opens the chat. */
  question?: string
  /** What came of the answer while the chat was closed. */
  unseen?: 'ready' | 'failed'
  onOpen: () => void
  onStop?: () => void
  /** Only there when a chat has begun. */
  onChat?: () => void
}

/** The chat while nobody uses it: a small bar at the bottom of the drawing. The rest of the chat loads with the first click. */
export function RestBar({ ref, selected, draft, doing, question, unseen, onOpen, onStop, onChat }: Props) {
  const { ask } = useI18n().t
  if (question && onChat) {
    return (
      <div ref={ref} data-rest data-bar data-ask className="floating flex h-[calc(var(--control)+8px)] w-85 max-w-full items-center gap-2 rounded-[10px] py-1 pr-1 pl-3">
        <MessageCircleQuestionMarkIcon className="size-3.5 shrink-0 text-accent-ink" aria-hidden="true" />
        <span role="status" className="min-w-0 flex-1 truncate text-ink">{question}</span>
        <button type="button" className="primary text-xs" onClick={onChat}>{ask.answer}</button>
      </div>
    )
  }
  const Icon = doing ? LoaderCircleIcon : SparklesIcon
  const text = doing || (unseen ? ask[unseen] : draft || (selected > 0 ? ask.aboutSelected(selected) : onChat ? ask.followUp : ask.title))
  return (
    <div ref={ref} data-rest data-bar className="floating flex h-[calc(var(--control)+8px)] w-85 max-w-full items-center gap-0.5 rounded-[10px] p-1">
      <button
        type="button"
        className="flex h-full min-w-0 flex-1 cursor-text items-center gap-2 rounded-md pl-2 text-left"
        aria-keyshortcuts={ASK_KEY}
        onClick={(doing || unseen) && onChat ? onChat : onOpen}
      >
        <Icon className={`size-3.5 shrink-0 text-accent-ink ${doing ? 'animate-spin motion-reduce:animate-none' : ''}`} aria-hidden="true" />
        <span role={doing || unseen ? 'status' : undefined} className={`min-w-0 flex-1 truncate ${unseen || (draft && !doing) ? 'text-ink' : 'text-muted'}`}>{text}</span>
        {!doing && !unseen && !draft && <kbd className="mr-1 rounded border border-line px-1.5 font-mono text-[11px] text-muted pointer-coarse:hidden" aria-hidden="true">{ASK_KEY}</kbd>}
      </button>
      {onChat && (
        <IconButton label={ask.open} className="relative" onClick={onChat}>
          <MessagesSquareIcon className="size-3.5" />
          {unseen && <span className="absolute top-1 right-1 size-1.5 rounded-full bg-accent" />}
        </IconButton>
      )}
      {doing && onStop ? (
        <IconButton label={ask.stop} className="outlined" onClick={onStop}><SquareIcon className="size-3 fill-current" /></IconButton>
      ) : (
        <span className="grid size-(--control) shrink-0 place-items-center rounded-md bg-track text-muted" aria-hidden="true"><ArrowUpIcon className="size-4" /></span>
      )}
    </div>
  )
}
