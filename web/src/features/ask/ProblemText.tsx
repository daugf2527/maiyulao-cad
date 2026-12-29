import { useI18n } from '../../i18n/useI18n'
import { errorText } from '../../lib/api'
import { resetText } from '../../lib/moment'

/** What went wrong, and when a limit ends. */
export function ProblemText({ problem, resetsAt }: { problem: unknown; resetsAt?: number }) {
  const { t, language } = useI18n()
  const time = resetText(resetsAt, language)
  return <>{errorText(problem, t)}{time && ` ${t.ask.resets(time)}`}</>
}
