import {
  CircleIcon, CopyIcon, createLucideIcon, HandIcon, MessageSquarePlusIcon, MoveIcon, RectangleHorizontalIcon, RulerIcon, SlashIcon,
  Trash2Icon, TypeIcon, type LucideIcon,
} from 'lucide-react'
import type { CommandId } from '../../lib/commands'
import type { Tool } from '../../lib/types'

/** The icon set has none for these two. */
const PolylineIcon = createLucideIcon('polyline', [['path', { d: 'M3 19h6V9h4a5 5 0 0 0 5-5', key: 'line' }]])
const ArcIcon = createLucideIcon('arc', [['path', { d: 'M4 19A15 15 0 0 1 19 4', key: 'arc' }]])

export type ToolButton = { id: CommandId & Tool; Icon: LucideIcon }
/** `edits` marks the tools that change the drawing. They are only there when it can be changed. */
export type ToolGroup = { id: 'view' | 'draw' | 'modify' | 'measure'; edits?: boolean; tools: ToolButton[] }

/** Every tool with a button, in order. A new command only needs a line here. */
export const TOOL_GROUPS: ToolGroup[] = [
  { id: 'view', tools: [{ id: 'pan', Icon: HandIcon }] },
  {
    id: 'draw',
    edits: true,
    tools: [
      { id: 'line', Icon: SlashIcon },
      { id: 'polyline', Icon: PolylineIcon },
      { id: 'rectangle', Icon: RectangleHorizontalIcon },
      { id: 'circle', Icon: CircleIcon },
      { id: 'arc', Icon: ArcIcon },
      { id: 'text', Icon: TypeIcon },
    ],
  },
  {
    id: 'modify',
    edits: true,
    tools: [
      { id: 'move', Icon: MoveIcon },
      { id: 'copy', Icon: CopyIcon },
      { id: 'erase', Icon: Trash2Icon },
    ],
  },
  {
    id: 'measure',
    tools: [
      { id: 'distance', Icon: RulerIcon },
      { id: 'note', Icon: MessageSquarePlusIcon },
    ],
  },
]
