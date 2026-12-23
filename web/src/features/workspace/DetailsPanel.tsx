import { useState, type CSSProperties, type ReactNode } from 'react'
import { ResizeHandle } from '../../ui/ResizeHandle'
import { usePanelSize } from '../../ui/usePanelSize'

/** The panel for the open tab: on the right of a wide screen, at the bottom of a small one. */
export function DetailsPanel({ open, children }: { open: boolean; children: ReactNode }) {
  const width = usePanelSize('details-width', { initial: 304, min: 260, max: 560 })
  const height = usePanelSize('details-height', {
    initial: Math.round(window.innerHeight * 0.46),
    min: 160,
    max: Math.round(window.innerHeight * 0.75),
  })
  // The content asks the CLI for work, so it waits for the first time the panel opens.
  const [wasOpen, setWasOpen] = useState(open)
  if (open && !wasOpen) setWasOpen(true)

  return (
    <aside
      aria-label="Details"
      style={{ '--width': `${width.size}px`, '--height': `${height.size}px` } as CSSProperties}
      className={`panel-motion relative z-10 shrink-0 bg-panel max-lg:max-h-3/4 ${
        open ? 'max-lg:h-(--height) lg:w-(--width)' : 'invisible max-lg:h-0 lg:w-0'
      }`}
    >
      <ResizeHandle label="Details width" edge="left" panel={width} className="max-lg:hidden" />
      <ResizeHandle label="Details height" edge="top" panel={height} className="lg:hidden" />
      <div className="h-full overflow-hidden">
        <div className="flex h-full flex-col border-line max-lg:border-t lg:w-(--width) lg:border-l">{wasOpen && children}</div>
      </div>
    </aside>
  )
}
