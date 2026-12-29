import { memo, type ReactNode } from 'react'
import { useI18n } from '../../i18n/useI18n'
import { momentText } from '../../lib/moment'
import { CopyButton } from '../../ui/CopyButton'
import { tip } from '../../ui/tip'

type Props = {
  /** When it was sent, or when the answer ended. */
  at?: number
  /** Today, as `toDateString` gives it. The time of another day also has its date. */
  today: string
  copies: string
  /** Not only under the pointer. */
  shown?: boolean
  className?: string
  /** One more button. */
  children?: ReactNode
}

/** The small row below a message. It always has its space, so nothing moves when it shows. */
export const MessageTools = ({ at, today, copies, shown, className = '', children }: Props) => (
  <div data-keeps-keys data-shown={shown ? '' : undefined} className={`message-tools flex items-center text-[11px] text-muted ${className}`}>
    {at !== undefined && (
      <>
        <Moment at={at} today={today} />
        {copies && <CopyButton small text={copies} />}
        {children}
      </>
    )}
  </div>
)

/** The browser is slow at writing a time, and the chat is drawn many times during an answer. */
const Moment = memo(({ at, today }: { at: number; today: string }) => {
  const { language } = useI18n()
  const text = momentText(at, today, language)
  if (!text) return null
  return <time dateTime={text.iso} {...tip(text.full)} className="mr-1 whitespace-nowrap tabular-nums">{text.short}</time>
})
