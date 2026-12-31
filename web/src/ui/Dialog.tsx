import type { ReactNode } from 'react'

type Props = {
  label: string
  className: string
  onClose: () => void
  /** A `<form method="dialog">` button inside closes it. Put long content in a `ScrollArea`. */
  children: ReactNode
}

/** A window over the page. The browser keeps the keyboard inside it, and Escape or a click outside closes it. */
export const Dialog = ({ label, className, onClose, children }: Props) => (
  <dialog
    ref={(node) => {
      if (!node || node.open) return
      node.showModal()
      // The browser goes to the first button. Go to the one that Enter should press, when there is one.
      node.querySelector<HTMLElement>('[data-main]')?.focus()
    }}
    aria-label={label}
    className={`floating pop m-auto max-h-[85dvh] origin-center flex-col overflow-hidden rounded-xl open:flex text-body backdrop:bg-black/40 ${className}`}
    onClose={onClose}
    onClick={(event) => event.target === event.currentTarget && event.currentTarget.close()}
  >
    {children}
  </dialog>
)
