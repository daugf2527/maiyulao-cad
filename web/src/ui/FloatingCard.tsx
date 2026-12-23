import type { ReactNode } from 'react'
import { XIcon } from 'lucide-react'
import { IconButton } from './Buttons'

/** The small card in the corner of the drawing. `action` replaces the close button. */
export function FloatingCard({ title, action, onClose, children }: {
  title: string
  action?: ReactNode
  onClose?: () => void
  children: ReactNode
}) {
  return (
    <section className="floating rise w-60 rounded-lg p-2.5" aria-label={title}>
      <header className="mb-1.5 flex items-center justify-between">
        <h2 className="font-semibold text-ink">{title}</h2>
        {action ?? <IconButton label="Close" onClick={onClose}><XIcon className="size-3.5" /></IconButton>}
      </header>
      {children}
    </section>
  )
}
