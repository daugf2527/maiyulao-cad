import type { CSSProperties, ReactNode } from 'react'
import { PanelLeftCloseIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { Logo, Wordmark } from '../../ui/Brand'
import { IconButton } from '../../ui/Buttons'
import { ResizeHandle } from '../../ui/ResizeHandle'
import { usePanelSize } from '../../ui/usePanelSize'

type Props = { open: boolean; children: ReactNode; foot: ReactNode; onCollapse: () => void }

/** The full-height left column: the brand on top, the layers below, and the AI program at the bottom. On a small screen it slides over the drawing, under the header. */
export function Sidebar({ open, children, foot, onCollapse }: Props) {
  const { t } = useI18n()
  const width = usePanelSize('sidebar-width', { initial: 256, min: 244, max: 440 })
  return (
    <aside
      aria-label={t.layers.title}
      style={{ '--width': `${width.size}px` } as CSSProperties}
      className={`panel-motion relative z-20 shrink-0 bg-shell max-lg:absolute max-lg:top-12 max-lg:bottom-0 max-lg:left-0 max-lg:w-72 max-lg:border-r max-lg:border-line max-lg:shadow-2xl ${
        open ? 'lg:w-(--width)' : 'invisible max-lg:-translate-x-full lg:w-0'
      }`}
    >
      {/* The content keeps its width and slides out to the left, so nothing in it wraps on the way. */}
      <div className="flex h-full justify-end overflow-hidden">
        <div className="flex h-full w-full shrink-0 flex-col lg:w-(--width)">
          {/* The same height and top edge as the header, so the name lines up with the file name. */}
          <div className="my-2 flex h-12 shrink-0 items-center gap-2.5 pr-3 pl-5 max-lg:hidden">
            <Logo size={34} />
            <Wordmark width={132} />
            <IconButton label={t.header.collapseSidebar} className="ml-auto" onClick={onCollapse}>
              <PanelLeftCloseIcon className="size-4" />
            </IconButton>
          </div>
          {children}
          <div className="shrink-0 px-3 pb-3">{foot}</div>
        </div>
      </div>
      <ResizeHandle label={t.panels.sidebarWidth} edge="right" panel={width} className="max-lg:hidden" />
    </aside>
  )
}
