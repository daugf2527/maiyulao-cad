import { XIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import type { CommandId } from '../../lib/commands'
import { IconButton } from '../../ui/Buttons'

type Props = {
  /** The running command, or null. */
  name: string | null
  prompt: string | null
  /** What else the command can do now. `keys` can also be typed. */
  options: { keys: string; name: string; isOffer: boolean }[]
  typed: string
  offers: { id: CommandId; name: string }[]
  cursor: number
  /** What Enter does, or null when it has nothing to do. */
  enter: string | null
  onRun: (id: CommandId) => void
  onOption: (keys: string) => void
  onEnter: () => void
  onCancel: () => void
}

const ENTER = '↵'

/** What the running command needs next, and what is being typed. It is only there when it has something to say. */
export function CommandLine({ name, prompt, options, typed, offers, cursor, enter, onRun, onOption, onEnter, onCancel }: Props) {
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
      <div className="flex items-center gap-1 py-1 pr-1 pl-3">
        <div className="flex min-h-(--control) min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
          <p role="status" className="min-w-0 text-body">
            {name && <span className="mr-2 font-semibold text-accent-ink">{name}</span>}
            {prompt}
          </p>
          {options.map((option) => (
            <button key={option.keys} type="button" className="control outlined px-2" onClick={() => onOption(option.keys)}>
              {option.name}
              {/* A pattern is typed as it is called, so its name is enough. */}
              <span className="font-mono text-accent-ink empty:hidden">{option.keys !== option.name && option.keys}{option.isOffer && ` ${ENTER}`}</span>
            </button>
          ))}
          {typed && (
            <span className="border-r-2 border-accent pr-0.5 font-mono font-medium text-ink" aria-label={t.commandLine.typed}>{typed}</span>
          )}
          {enter && (
            <button type="button" className="primary ml-1" onClick={onEnter}>
              {enter}
              <span className="font-mono" aria-hidden="true">{ENTER}</span>
            </button>
          )}
        </div>
        <IconButton label={t.common.cancel} data-cancels onClick={onCancel}>
          <XIcon className="size-3.5" />
        </IconButton>
      </div>
    </div>
  )
}
