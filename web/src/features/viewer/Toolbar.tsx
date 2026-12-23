import { HandIcon, MagnetIcon, MaximizeIcon, MessageSquarePlusIcon, MinusIcon, MousePointer2Icon, PlusIcon, RulerIcon } from 'lucide-react'
import { keysFor, osFrom } from '../../lib/platform'
import type { Tool } from '../../lib/types'
import { IconButton } from '../../ui/Buttons'

const TOOLS: { id: Tool; label: string; Icon: typeof HandIcon }[] = [
  { id: 'select', label: 'Select (V). Drag to select many', Icon: MousePointer2Icon },
  { id: 'pan', label: 'Move (H)', Icon: HandIcon },
  { id: 'measure', label: 'Measure (M)', Icon: RulerIcon },
  { id: 'note', label: 'Add a note (N)', Icon: MessageSquarePlusIcon },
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
  return (
    <div role="toolbar" aria-label="Drawing tools" className="floating flex items-center gap-0.5 rounded-[10px] p-1">
      {TOOLS.map(({ id, label, Icon }) => (
        <IconButton key={id} label={label} aria-pressed={tool === id} onClick={() => onTool(id)}>
          <Icon className="size-3.5" />
        </IconButton>
      ))}
      <IconButton label={`Object snap ${snap ? 'on' : 'off'} (${SNAP_KEYS})`} aria-pressed={snap} onClick={onSnap}>
        <MagnetIcon className="size-3.5" />
      </IconButton>
      <span className="mx-1 h-4 w-px bg-line" />
      <IconButton label="Zoom out" className="max-sm:hidden" onClick={() => onZoom(1 / 1.4)}>
        <MinusIcon className="size-3.5" />
      </IconButton>
      <span className="w-11 text-xs text-center font-medium text-muted tabular-nums max-sm:hidden">{zoom}%</span>
      <IconButton label="Zoom in" className="max-sm:hidden" onClick={() => onZoom(1.4)}>
        <PlusIcon className="size-3.5" />
      </IconButton>
      <IconButton label="Fit to screen (F, or double-click the wheel)" onClick={onFit}>
        <MaximizeIcon className="size-3.5" />
      </IconButton>
    </div>
  )
}
