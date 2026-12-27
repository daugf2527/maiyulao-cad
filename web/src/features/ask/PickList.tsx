import { useEffect, useRef, type CSSProperties, type ReactNode } from 'react'
import { CheckIcon } from 'lucide-react'
import { tip } from '../../ui/tip'
import { optionId } from './typed'

export type PickItem = {
  id: string
  name: string
  icon?: ReactNode
  /** Small words at the end of the row. */
  note?: string
  /** Only for things that can be on or off. */
  checked?: boolean
  pick: () => void
}

type Props = {
  id: string
  label: string
  items: PickItem[]
  /** The row that Enter picks. */
  active: number
  onActive: (index: number) => void
  /** Shown when there is no row. */
  empty: string
  /** Where it opens, see `.prompt-menu`. */
  place: CSSProperties
}

/** A list above the bar. The keyboard stays in the question, and one light glides to the row that Enter picks. */
export function PickList({ id, label, items, active, onActive, empty, place }: Props) {
  const list = useRef<HTMLDivElement>(null)
  /** The pointer is where the light is already. Moving the list then would pull the row away from it. */
  const byPointer = useRef(false)
  useEffect(() => {
    if (!byPointer.current) list.current?.querySelector('[aria-selected=true]')?.scrollIntoView({ block: 'nearest' })
    byPointer.current = false
  }, [active, items.length])
  return (
    <div className="prompt-menu floating pop overflow-y-auto rounded-lg p-1" style={place}>
      <div ref={list} id={id} role="listbox" aria-label={label} className="relative">
        {items.length === 0 && <p className="flex h-(--row) items-center px-2 text-xs text-muted">{empty}</p>}
        {items.length > 0 && <span className="pick-light" style={{ translate: `0 calc(var(--row) * ${active})` }} aria-hidden="true" />}
        {items.map(({ id: key, name, icon, note, checked, pick }, index) => (
          <div
            key={key}
            id={optionId(id, index)}
            role="option"
            aria-selected={index === active}
            aria-checked={checked}
            className="relative flex h-(--row) cursor-pointer items-center gap-2 px-2"
            onPointerMove={() => {
              if (index === active) return
              byPointer.current = true
              onActive(index)
            }}
            onClick={pick}
          >
            {icon && <span className="shrink-0 text-muted" aria-hidden="true">{icon}</span>}
            <span {...tip(name)} className="min-w-0 truncate font-medium text-ink">{name}</span>
            {note && <span className="ml-auto max-w-[65%] min-w-0 shrink truncate pl-2 text-xs text-muted">{note}</span>}
            {checked !== undefined && <CheckIcon className={`size-3.5 shrink-0 text-ink ${note ? '' : 'ml-auto'} ${checked ? '' : 'invisible'}`} aria-hidden="true" />}
          </div>
        ))}
      </div>
    </div>
  )
}
