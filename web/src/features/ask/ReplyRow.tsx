import { MessageCircleQuestionMarkIcon } from 'lucide-react'
import type { Reply, Request } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'

/** What the AI asked and what the person said, small, once it is over. A search says so in its own row. */
export function ReplyRow({ request, reply, ended, running }: { request: Request; reply?: Reply; ended?: boolean; running: boolean }) {
  const { t, language } = useI18n()
  if (request.kind === 'search' || (!reply && !ended && running)) return null
  const answers = reply && 'answers' in reply ? reply.answers : []
  const list = new Intl.ListFormat(language, { type: 'conjunction', style: 'narrow' })
  return (
    <dl className="rise flex flex-col gap-2 text-xs">
      {request.questions.map(({ question }, i) => (
        <div key={i} className="flex gap-2">
          <MessageCircleQuestionMarkIcon className="mt-px size-3.5 shrink-0 text-muted" aria-hidden="true" />
          <div className="min-w-0 break-words">
            <dt className="text-muted">{question}</dt>
            <dd className={answers[i] ? 'font-medium text-ink' : 'text-muted'}>{answers[i] ? list.format(answers[i]) : reply ? t.ask.skipped : t.ask.notAnswered}</dd>
          </div>
        </div>
      ))}
    </dl>
  )
}
