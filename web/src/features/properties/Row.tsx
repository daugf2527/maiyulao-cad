import type { ReactNode } from 'react'
import { ChevronDownIcon } from 'lucide-react'

/** The button of a menu at the right end of a row. */
export const ROW_BUTTON = 'control -mr-1.5 min-w-0 max-w-36 justify-end! px-1.5 text-xs text-ink!'

/** A name with a menu behind it. */
export function Row({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-3 text-xs [&>:last-child]:flex [&>:last-child]:min-w-0 [&>:last-child]:justify-end">
      <span className="shrink-0 text-muted">{name}</span>
      {children}
    </div>
  )
}

/** What the button of a row shows. `dot` is a colour. */
export const RowValue = ({ text, dot }: { text: string; dot?: string }) => (
  <>
    {dot && <span className="size-2 shrink-0 rounded-[3px]" style={{ background: dot }} />}
    <span className="min-w-0 truncate">{text}</span>
    <ChevronDownIcon className="size-3 shrink-0 text-muted" aria-hidden="true" />
  </>
)
