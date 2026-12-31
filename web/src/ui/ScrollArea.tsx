import type { ComponentProps, UIEvent } from 'react'

const FADE = 20

/** Grows with the first pixels of scrolling, so nothing is faded while the list is at its start. */
const fade = ({ currentTarget: area }: UIEvent<HTMLElement>) =>
  area.style.setProperty('--fade', `${Math.min(FADE, Math.max(0, area.scrollTop))}px`)

/** Anything that scrolls. Keep its title outside, so only the content moves and fades out under the title. */
export const ScrollArea = ({ className = '', ...props }: ComponentProps<'div'>) => (
  <div className={`scroll-area ${className}`} onScroll={fade} {...props} />
)
