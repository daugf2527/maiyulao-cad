import type { ReactNode } from 'react'
import { MaximizeIcon, MinusIcon, PlusIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { shortName } from '../../lib/commands'
import { IconButton } from '../../ui/Buttons'

const STEP = 1.4

/** `children` come first. Fingers zoom by pinching, so a small screen only keeps the button that shows everything. */
export function ZoomBar({ zoom, onZoom, onFit, children }: {
  zoom: number
  onZoom: (factor: number) => void
  onFit: () => void
  children?: ReactNode
}) {
  const { t } = useI18n()
  return (
    <div
      role="toolbar"
      aria-label={t.tools.zoom}
      className="floating flex items-center gap-0.5 rounded-[10px] p-1"
      onMouseDown={(event) => event.preventDefault()}
    >
      {children}
      <IconButton label={t.tools.zoomOut} className="@max-md:hidden" onClick={() => onZoom(1 / STEP)}>
        <MinusIcon className="size-3.5" />
      </IconButton>
      <span className="w-11 text-center text-xs font-medium text-muted tabular-nums @max-md:hidden">{`${zoom}%`}</span>
      <IconButton label={t.tools.zoomIn} className="@max-md:hidden" onClick={() => onZoom(STEP)}>
        <PlusIcon className="size-3.5" />
      </IconButton>
      <IconButton label={t.tools.fit} typed={`${shortName('zoom')} E`} onClick={onFit}>
        <MaximizeIcon className="size-3.5" />
      </IconButton>
    </div>
  )
}
