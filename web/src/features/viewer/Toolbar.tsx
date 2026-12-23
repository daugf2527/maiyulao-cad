import { HandIcon, MagnetIcon, MaximizeIcon, MessageSquarePlusIcon, MinusIcon, MousePointer2Icon, PlusIcon, RulerIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { keysFor, osFrom } from '../../lib/platform'
import type { Tool } from '../../lib/types'
import { IconButton } from '../../ui/Buttons'

const TOOLS: { id: Tool; Icon: typeof HandIcon }[] = [
  { id: 'select', Icon: MousePointer2Icon },
  { id: 'pan', Icon: HandIcon },
  { id: 'measure', Icon: RulerIcon },
  { id: 'note', Icon: MessageSquarePlusIcon },
]

const SNAP_KEYS = keysFor(osFrom(navigator.userAgent)).snap.join(' ')

export function Toolbar({ tool, zoom, snap, onTool, onSnap, onZoom, onFit }: {
  tool: Tool
  zoom: number
  snap: boolean
  onTool: (tool: Tool) => void
  onSnap: () => void
  onZoom: (factor: number) => void
  onFit: () => void
}) {
  const { t } = useI18n()
  return (
    <div role="toolbar" aria-label={t.tools.label} className="floating flex items-center gap-0.5 rounded-[10px] p-1">
      {TOOLS.map(({ id, Icon }) => (
        <IconButton key={id} label={t.tools[id]} aria-pressed={tool === id} onClick={() => onTool(id)}>
          <Icon className="size-3.5" />
        </IconButton>
      ))}
      <IconButton label={t.tools.snap(snap, SNAP_KEYS)} aria-pressed={snap} onClick={onSnap}>
        <MagnetIcon className="size-3.5" />
      </IconButton>
      <span className="mx-1 h-4 w-px bg-line" />
      <IconButton label={t.tools.zoomOut} className="max-sm:hidden" onClick={() => onZoom(1 / 1.4)}>
        <MinusIcon className="size-3.5" />
      </IconButton>
      <span className="w-11 text-xs text-center font-medium text-muted tabular-nums max-sm:hidden">{`${zoom}%`}</span>
      <IconButton label={t.tools.zoomIn} className="max-sm:hidden" onClick={() => onZoom(1.4)}>
        <PlusIcon className="size-3.5" />
      </IconButton>
      <IconButton label={t.tools.fit} onClick={onFit}>
        <MaximizeIcon className="size-3.5" />
      </IconButton>
    </div>
  )
}
