import { ArrowUpIcon, SquareIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { IconButton } from '../../ui/Buttons'

type Props = { running: boolean; ready: boolean; onSend: () => void; onStop: () => void }

/** One button: the arrow turns into the square that stops the answer. */
export function SendButton({ running, ready, onSend, onStop }: Props) {
  const { ask } = useI18n().t
  return (
    <IconButton label={running ? ask.stop : ask.send} className="primary turning px-0" disabled={!running && !ready} onClick={running ? onStop : onSend}>
      <ArrowUpIcon className="size-4" data-off={running ? '' : undefined} />
      <SquareIcon className="size-3 fill-current" data-off={running ? undefined : ''} />
    </IconButton>
  )
}
