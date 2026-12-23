import type { ComponentProps } from 'react'
import { CheckIcon } from 'lucide-react'
import { Menu } from './Menu'
import { ScrollArea } from './ScrollArea'
import { tip } from './tip'

/** `color` shows a small square in front of the name. */
type Choice<T extends string> = { id: T; name: string; lang?: string; color?: string }

/** A menu for picking one of a few things. Use it instead of the browser's own `<select>`. */
export function ChoiceMenu<T extends string>({ choices, value, onChange, ...menu }: Omit<
  ComponentProps<typeof Menu>,
  'children' | 'menuClass'
> & {
  choices: Choice<T>[]
  value: T | undefined
  onChange: (id: T) => void
}) {
  return (
    <Menu {...menu} menuClass="w-max min-w-full max-w-52 py-1">
      <ScrollArea className="max-h-80">
        {choices.map(({ id, name, lang, color }) => (
          <button
            key={id}
            type="button"
            role="menuitemradio"
            aria-checked={id === value}
            className="row px-2 focus-visible:-outline-offset-2"
            onClick={() => onChange(id)}
          >
            {color && <span className="size-2 shrink-0 rounded-[3px]" style={{ background: color }} />}
            <span lang={lang} {...tip(name)} className="min-w-0 flex-1 truncate font-medium text-ink">{name}</span>
            {/* Always takes its space, so the width stays the same whichever is chosen. */}
            <CheckIcon className={`size-3.5 shrink-0 text-accent-ink ${id === value ? '' : 'invisible'}`} aria-hidden="true" />
          </button>
        ))}
      </ScrollArea>
    </Menu>
  )
}
