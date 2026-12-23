import { CheckIcon, XIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import type { CommandId } from '../../lib/commands'

type Props = {
  /** The running command, or null. */
  name: string | null
  prompt: string | null
  typed: string
  offers: { id: CommandId; name: string }[]
  cursor: number
  canEnter: boolean
  onRun: (id: CommandId) => void
  onEnter: () => void
  onCancel: () => void
}

/** What the running command needs next, and what is being typed. It is only there when it has something to say. */
export function CommandLine({ name, prompt, typed, offers, cursor, canEnter, onRun, onEnter, onCancel }: Props) {
  const { t } = useI18n()
  if (!prompt && !typed) return null
  return (
    <div
      className="floating rise flex max-w-full flex-col rounded-[10px] text-xs"
      // The keyboard belongs to the drawing, so a click here must not take it.
      onMouseDown={(event) => event.preventDefault()}
    >
      {offers.length > 0 && (
        <ul aria-label={t.commandLine.offers} className="flex flex-col border-b border-line p-1">
          {offers.map((offer, i) => (
            <li key={offer.id}>
              <button type="button" className={`row px-2 ${i === cursor ? 'bg-accent-soft' : ''}`} onClick={() => onRun(offer.id)}>
                <span className="w-16 font-mono font-medium text-ink">{offer.name}</span>
                <span className="text-muted">{t.commands[offer.id]}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="flex min-h-8 items-center gap-2 py-1 pr-1 pl-3">
        <p role="status" className="min-w-0 text-body">
          {name && <span className="mr-2 font-semibold text-accent-ink">{name}</span>}
          {prompt}
        </p>
        {typed && (
          <span className="border-r-2 border-accent pr-0.5 font-mono font-medium text-ink" aria-label={t.commandLine.typed}>{typed}</span>
        )}
        {canEnter && (
          <button type="button" className="primary ml-1" onClick={onEnter}>
            <CheckIcon className="size-3.5" aria-hidden="true" />
            {t.common.done}
          </button>
        )}
        <button type="button" className="control" aria-label={t.common.cancel} title={t.common.cancel} onClick={onCancel}>
          <XIcon className="size-3.5" />
        </button>
      </div>
    </div>
  )
}
