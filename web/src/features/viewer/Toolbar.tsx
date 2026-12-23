import {
  CopyIcon, HandIcon, MaximizeIcon, MessageSquarePlusIcon, MinusIcon, MousePointer2Icon, MoveIcon, PlusIcon, Redo2Icon, RulerIcon,
  Trash2Icon, Undo2Icon,
} from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { shortName, type CommandId } from '../../lib/commands'
import { keysFor, osFrom } from '../../lib/platform'
import type { Tool } from '../../lib/types'
import { IconButton } from '../../ui/Buttons'

type Command = { id: CommandId & Tool; Icon: typeof HandIcon; className?: string }
const LOOK: Command[] = [
  // A finger already moves the drawing, so a phone does not need this one.
  { id: 'pan', Icon: HandIcon, className: '@max-xl:hidden' },
  { id: 'distance', Icon: RulerIcon },
  { id: 'note', Icon: MessageSquarePlusIcon },
]
const CHANGE: Command[] = [
  { id: 'move', Icon: MoveIcon },
  { id: 'copy', Icon: CopyIcon },
  { id: 'erase', Icon: Trash2Icon },
]
const KEYS = keysFor(osFrom(navigator.userAgent))

const Line = ({ className = '' }) => <span className={`mx-1 h-4 w-px bg-line @max-xl:mx-0.5 ${className}`} />

export function Toolbar({ tool, zoom, canUndo, canRedo, onSelect, onRun, onZoom, onFit }: {
  tool: Tool
  zoom: number
  canUndo: boolean
  canRedo: boolean
  onSelect: () => void
  onRun: (id: CommandId) => void
  onZoom: (factor: number) => void
  onFit: () => void
}) {
  const { t } = useI18n()
  const buttons = (commands: Command[]) =>
    commands.map(({ id, Icon, className }) => (
      <IconButton
        key={id}
        label={t.tools.withKeys(t.commands[id], shortName(id))}
        aria-pressed={tool === id}
        className={className}
        onClick={() => onRun(id)}
      >
        <Icon className="size-3.5" />
      </IconButton>
    ))
  return (
    <div
      role="toolbar"
      aria-label={t.tools.label}
      className="floating flex items-center gap-0.5 rounded-[10px] p-1"
      // The keyboard belongs to the drawing, so a click here must not take it.
      onMouseDown={(event) => event.preventDefault()}
    >
      <IconButton label={t.tools.withKeys(t.tools.select, KEYS.cancel.join(' '))} aria-pressed={tool === 'select'} onClick={onSelect}>
        <MousePointer2Icon className="size-3.5" />
      </IconButton>
      {buttons(LOOK)}
      <Line />
      {buttons(CHANGE)}
      <Line />
      <IconButton label={t.tools.withKeys(t.commands.undo, KEYS.undo.join(' '))} disabled={!canUndo} onClick={() => onRun('undo')}>
        <Undo2Icon className="size-3.5" />
      </IconButton>
      <IconButton label={t.tools.withKeys(t.commands.redo, KEYS.redo.join(' '))} disabled={!canRedo} onClick={() => onRun('redo')}>
        <Redo2Icon className="size-3.5" />
      </IconButton>
      <Line className="@max-xl:hidden" />
      <IconButton label={t.tools.zoomOut} className="@max-xl:hidden" onClick={() => onZoom(1 / 1.4)}>
        <MinusIcon className="size-3.5" />
      </IconButton>
      <span className="w-11 text-center text-xs font-medium text-muted tabular-nums @max-xl:hidden">{`${zoom}%`}</span>
      <IconButton label={t.tools.zoomIn} className="@max-xl:hidden" onClick={() => onZoom(1.4)}>
        <PlusIcon className="size-3.5" />
      </IconButton>
      <IconButton label={t.tools.withKeys(t.tools.fit, `${shortName('zoom')} E`)} onClick={onFit}>
        <MaximizeIcon className="size-3.5" />
      </IconButton>
    </div>
  )
}
