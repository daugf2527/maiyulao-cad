import type { Ref } from 'react'
import { MessageCircleQuestionMarkIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'

/** What the AI wants to know, while the chat is closed. It waits until the person opens the chat. */
export function QuestionBar({ ref, question, onAnswer }: { ref?: Ref<HTMLDivElement>; question: string; onAnswer: () => void }) {
  const { ask } = useI18n().t
  return (
    <div ref={ref} data-rest data-bar data-ask className="floating flex h-[calc(var(--control)+8px)] w-85 max-w-full items-center gap-2 rounded-[10px] py-1 pr-1 pl-3">
      <MessageCircleQuestionMarkIcon className="size-3.5 shrink-0 text-accent-ink" aria-hidden="true" />
      <span role="status" className="min-w-0 flex-1 truncate text-ink">{question}</span>
      <button type="button" className="primary text-xs" onClick={onAnswer}>{ask.answer}</button>
    </div>
  )
}
