import { useRef, useState, type KeyboardEvent, type ReactNode } from 'react'

type Props = {
  label: string
  /** What the button shows, and how it looks. */
  button: ReactNode
  buttonClass?: string
  menuClass?: string
  /** The side of the button that the list lines up with. */
  align?: 'left' | 'right'
  disabled?: boolean
  /** The items need the role `menuitem` or `menuitemradio`. */
  children: ReactNode
}

const SIDES = { left: 'left-0 origin-top-left', right: 'right-0 origin-top-right' }

const ITEM = '[role^=menuitem]:not(:disabled)'

/** A button that opens a small list. The arrow keys move in it. It closes on a choice, on Escape and when the focus leaves. */
export function Menu({ label, button, buttonClass = 'control', menuClass = 'w-56', align = 'right', disabled, children }: Props) {
  const [open, setOpen] = useState(false)
  const buttonRef = useRef<HTMLButtonElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const close = () => setOpen(false)
  /** Leaves the keyboard where it was, on the button. */
  const closeAndReturn = () => {
    buttonRef.current?.focus()
    close()
  }

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Escape' && open) {
      // Only the menu closes. Without this the page would also put the current tool away.
      event.stopPropagation()
      closeAndReturn()
    }
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return
    event.preventDefault()
    if (!open) {
      setOpen(true)
      return
    }
    const items = [...(listRef.current?.querySelectorAll<HTMLElement>(ITEM) ?? [])]
    const focused = items.findIndex((item) => item === document.activeElement)
    const step = event.key === 'ArrowDown' ? 1 : -1
    // The first press goes to the chosen item, when there is one.
    const start = items.findIndex((item) => item.ariaChecked === 'true')
    const next = focused >= 0 ? focused + step : start >= 0 ? start : step > 0 ? 0 : -1
    items.at(next % items.length)?.focus()
  }

  return (
    <div
      className="relative"
      // Safari does not focus a clicked button. Without this and focus() below, the menu closes before the click arrives.
      onMouseDown={(e) => e.preventDefault()}
      onKeyDown={onKeyDown}
      onBlur={(e) => !e.currentTarget.contains(e.relatedTarget) && close()}
    >
      <button
        ref={buttonRef}
        type="button"
        className={buttonClass}
        aria-label={label}
        title={label}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={disabled}
        onClick={(e) => {
          e.currentTarget.focus()
          setOpen(!open)
        }}
      >
        {button}
      </button>
      {open && (
        <div
          ref={listRef}
          role="menu"
          aria-label={label}
          onClick={(e) => (e.target as Element).closest(ITEM) && closeAndReturn()}
          className={`floating pop absolute top-full z-30 mt-1.5 rounded-lg px-1 ${SIDES[align]} ${menuClass}`}
        >
          {children}
        </div>
      )}
    </div>
  )
}
