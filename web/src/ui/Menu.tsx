import { useState, type ReactNode } from 'react'

type Props = {
  label: string
  /** What the button shows, and how it looks. */
  button: ReactNode
  buttonClass?: string
  menuClass?: string
  disabled?: boolean
  children: (close: () => void) => ReactNode
}

/** A button that opens a small list. It closes on Escape and when the focus leaves. */
export function Menu({ label, button, buttonClass = 'control', menuClass = 'w-56', disabled, children }: Props) {
  const [open, setOpen] = useState(false)
  const close = () => setOpen(false)
  return (
    <div
      className="relative"
      // Safari does not focus a clicked button. Without this and focus() below, the menu closes before the click arrives.
      onMouseDown={(e) => e.preventDefault()}
      onKeyDown={(e) => e.key === 'Escape' && close()}
      onBlur={(e) => !e.currentTarget.contains(e.relatedTarget) && close()}
    >
      <button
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
          role="menu"
          aria-label={label}
          className={`floating pop absolute top-full right-0 z-30 mt-1.5 rounded-lg px-1 ${menuClass}`}
        >
          {children(close)}
        </div>
      )}
    </div>
  )
}
