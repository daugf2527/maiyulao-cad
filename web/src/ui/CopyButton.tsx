import { useEffect, useState } from 'react'
import { CheckIcon, CopyIcon, TriangleAlertIcon } from 'lucide-react'
import { useI18n } from '../i18n/useI18n'
import { IconButton } from './Buttons'

const ICONS = { ready: CopyIcon, copied: CheckIcon, failed: TriangleAlertIcon }
/** How long it says what happened. */
const SHOWN_MS = 2000

/** Copies a text, and says whether that worked. `small` is for a row of small text. */
export function CopyButton({ text, small = false }: { text: string; small?: boolean }) {
  const { common } = useI18n().t
  const [state, setState] = useState<keyof typeof ICONS>('ready')
  useEffect(() => {
    if (state === 'ready') return
    const timer = setTimeout(() => setState('ready'), SHOWN_MS)
    return () => clearTimeout(timer)
  }, [state])
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text)
      setState('copied')
    } catch {
      setState('failed')
    }
  }
  const Icon = ICONS[state]
  return (
    <>
      <IconButton label={state === 'copied' ? common.copied : common.copy} className={small ? 'quiet' : ''} onClick={() => void copy()}>
        <Icon className={small ? 'size-[11px]' : 'size-3.5'} />
      </IconButton>
      {state === 'failed' && <span role="alert" className={`${small ? 'text-[11px]' : 'text-xs'} whitespace-nowrap text-accent-ink`}>{common.copyFailed}</span>}
      <span role="status" className="sr-only">{state === 'copied' && common.copied}</span>
    </>
  )
}
