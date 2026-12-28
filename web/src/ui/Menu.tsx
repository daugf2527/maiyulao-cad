import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react'
import { tip } from './tip'

type Props = {
  label: string
  /** What the button shows, and how it looks. */
  button: ReactNode
  buttonClass?: string
  /** Where the button is in its row, such as whether it may shrink. */
  className?: string
  menuClass?: string
  /** The side of the button that the list lines up with. */
  align?: 'left' | 'right'
  /** Opens upward, for a button at the bottom of the page. */
  up?: boolean
  disabled?: boolean
  onOpen?: () => void
  /** Holds more than a list: any buttons and words. It stays open when one of them is used. */
  dialog?: boolean
  /** Without `dialog`, the items need the role `menuitem` or `menuitemradio`. */
  children: ReactNode
}

const SIDES = { left: 'left-0', right: 'right-0' }
const ORIGINS = {
  down: { left: 'top-full mt-1.5 origin-top-left', right: 'top-full mt-1.5 origin-top-right' },
  up: { left: 'bottom-full mb-1.5 origin-bottom-left', right: 'bottom-full mb-1.5 origin-bottom-right' },
}

const ITEM = '[role^=menuitem]:not(:disabled)'
const CONTROL = 'button:not(:disabled), a[href]'

/** A button that opens a small list. The arrow keys move in it. It closes on a choice, on Escape and when the focus leaves. */
export function Menu({ label, button, buttonClass = 'control', className = '', menuClass = 'w-56', align = 'right', up, disabled, dialog, children, onOpen }: Props) {
  const [open, setOpen] = useState(false)
  const buttonRef = useRef<HTMLButtonElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const close = () => setOpen(false)
  const show = () => {
    setOpen(true)
    onOpen?.()
  }
  /** Leaves the keyboard where it was, on the button. */
  const closeAndReturn = () => {
    buttonRef.current?.focus()
    close()
  }

  // A button in it that is gone took the keyboard along. Then Escape and a click elsewhere would no longer close it.
  useEffect(() => {
    if (open && document.activeElement === document.body) buttonRef.current?.focus()
  })

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Escape' && open) {
      // Only the menu closes. Without this the page would also put the current tool away.
      event.stopPropagation()
      closeAndReturn()
    }
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return
    event.preventDefault()
    if (!open) {
      show()
      return
    }
    const items = [...(listRef.current?.querySelectorAll<HTMLElement>(dialog ? CONTROL : ITEM) ?? [])]
    const focused = items.findIndex((item) => item === document.activeElement)
    const step = event.key === 'ArrowDown' ? 1 : -1
    // The first press goes to the chosen item, when there is one.
    const start = items.findIndex((item) => item.ariaChecked === 'true')
    const next = focused >= 0 ? focused + step : start >= 0 ? start : step > 0 ? 0 : -1
    items.at(next % items.length)?.focus()
  }

  return (
    <div
      className={`relative ${className}`}
      // Safari does not focus a clicked button. Without this and focus() below, the menu closes before the click arrives.
      // Words to copy take the focus themselves.
      onMouseDown={(e) => !(e.target as Element).closest('code') && e.preventDefault()}
      onKeyDown={onKeyDown}
      // Another window in front, such as a page to sign in, is not a way out of it.
      onBlur={(e) => !e.currentTarget.contains(e.relatedTarget) && !(dialog && !document.hasFocus()) && close()}
    >
      <button
        ref={buttonRef}
        type="button"
        className={buttonClass}
        aria-label={label}
        {...tip(label)}
        aria-haspopup={dialog ? 'dialog' : 'menu'}
        aria-expanded={open}
        disabled={disabled}
        onClick={(e) => {
          e.currentTarget.focus()
          if (open) close()
          else show()
        }}
      >
        {button}
      </button>
      {open && (
        <div
          ref={listRef}
          data-menu
          role={dialog ? 'dialog' : 'menu'}
          aria-label={label}
          onClick={(e) => !dialog && (e.target as Element).closest(ITEM) && closeAndReturn()}
          className={`floating pop absolute z-30 rounded-lg px-1 ${SIDES[align]} ${ORIGINS[up ? 'up' : 'down'][align]} ${menuClass}`}
        >
          {children}
        </div>
      )}
    </div>
  )
}
