import { BanIcon, GlobeIcon, MessageCircleQuestionMarkIcon, PencilRulerIcon } from 'lucide-react'
import type { Reply, Request } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'

/** What the AI asked and what the person said, small, once it is over. */
export function ReplyRow({ request, reply, ended, running }: { request: Request; reply?: Reply; ended?: boolean; running: boolean }) {
  const { t, language } = useI18n()
  if (request.kind !== 'questions') {
    // The same words can be searched twice. Keep the decision with its request, independent of result order.
    if (!ended || !reply || !('permission' in reply)) return null
    const no = reply.permission === 'no'
    const Icon = no ? BanIcon : request.kind === 'search' ? GlobeIcon : PencilRulerIcon
    const choice = no ? t.ask.refused : reply.permission === 'always' ? t.ask.always : t.ask.yesOnce
    return (
      <p className="flex items-center gap-2 text-xs text-muted">
        <Icon className="size-3.5 shrink-0" aria-hidden="true" />
        <span className="min-w-0 break-words">{`${request.kind === 'search' ? request.words : t.ask.mayDraw} · ${choice}`}</span>
      </p>
    )
  }
  if (!reply && !ended && running) return null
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
