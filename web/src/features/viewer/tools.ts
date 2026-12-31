import {
  BringToFrontIcon, CircleIcon, CopyIcon, createLucideIcon, Grid2x2Icon, HandIcon, MessageSquarePlusIcon, MoveIcon, RectangleHorizontalIcon, RotateCwIcon,
  RulerIcon, ScalingIcon, ScissorsIcon, SlashIcon, Trash2Icon, TypeIcon, type LucideIcon,
} from 'lucide-react'
import type { CommandId } from '../../lib/commands'
import type { Tool } from '../../lib/types'

/** The icon set has none for these. */
const PolylineIcon = createLucideIcon('polyline', [['path', { d: 'M3 19h6V9h4a5 5 0 0 0 5-5', key: 'line' }]])
const ArcIcon = createLucideIcon('arc', [['path', { d: 'M4 19A15 15 0 0 1 19 4', key: 'arc' }]])

const EllipseIcon = createLucideIcon('ellipse', [['ellipse', { cx: 12, cy: 12, rx: 10, ry: 6, key: 'ellipse' }]])
const HatchIcon = createLucideIcon('hatch', [['rect', { x: 3, y: 3, width: 18, height: 18, rx: 2, key: 'area' }], ['path', { d: 'M3 13 13 3M3 21 21 3M11 21l10-10', key: 'lines' }]])
const DimensionIcon = createLucideIcon('dimension', [['path', { d: 'M3 20V6M21 20V6M3 10h18M6 7l-3 3 3 3M18 7l3 3-3 3', key: 'size' }]])
const LeaderIcon = createLucideIcon('leader', [['path', { d: 'M4 20 14 8h7M4 14v6h6', key: 'arrow' }]])

const MultilineIcon = createLucideIcon('multiline', [['path', { d: 'M4 8V5h10v3M9 5v9M7 14h4M17 9h4M17 14h4M4 19h17', key: 'lines' }]])

const MirrorIcon = createLucideIcon('mirror', [['path', { d: 'm3 7 5 5-5 5V7M21 7l-5 5 5 5V7M12 20v2M12 14v2M12 8v2M12 2v2', key: 'mirror' }]])
const OffsetIcon = createLucideIcon('offset', [['path', { d: 'M4 20V10a6 6 0 0 1 6-6h10M11 20v-6a3 3 0 0 1 3-3h6', key: 'offset' }]])
const ExtendIcon = createLucideIcon('extend', [['path', { d: 'M3 12h13M12 8l4 4-4 4M21 4v16', key: 'extend' }]])
const BreakIcon = createLucideIcon('break', [['path', { d: 'M3 12h6M15 12h6M9 8v8M15 8v8', key: 'break' }]])
const JoinIcon = createLucideIcon('join', [['path', { d: 'M3 12h7M14 12h7', key: 'join' }], ['circle', { cx: 12, cy: 12, r: 2, key: 'dot' }]])
const FilletIcon = createLucideIcon('fillet', [['path', { d: 'M4 20v-6A10 10 0 0 1 14 4h6', key: 'fillet' }]])
const ChamferIcon = createLucideIcon('chamfer', [['path', { d: 'M4 20v-8l8-8h8', key: 'chamfer' }]])

export type ToolButton = { id: CommandId & Tool; Icon: LucideIcon }
/** `edits` marks the tools that change the drawing. They are only there when it can be changed. */
export type ToolGroup = { id: 'view' | 'draw' | 'annotate' | 'modify' | 'measure'; edits?: boolean; tools: ToolButton[] }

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
      { id: 'ellipse', Icon: EllipseIcon },
      { id: 'hatch', Icon: HatchIcon },
    ],
  },
  {
    id: 'annotate',
    edits: true,
    tools: [
      { id: 'text', Icon: TypeIcon },
      { id: 'mtext', Icon: MultilineIcon },
      { id: 'dimension', Icon: DimensionIcon },
      { id: 'leader', Icon: LeaderIcon },
    ],
  },
  {
    id: 'modify',
    edits: true,
    tools: [
      { id: 'move', Icon: MoveIcon },
      { id: 'copy', Icon: CopyIcon },
      { id: 'rotate', Icon: RotateCwIcon },
      { id: 'scale', Icon: ScalingIcon },
      { id: 'mirror', Icon: MirrorIcon },
      { id: 'offset', Icon: OffsetIcon },
      { id: 'trim', Icon: ScissorsIcon },
      { id: 'extend', Icon: ExtendIcon },
      { id: 'break', Icon: BreakIcon },
      { id: 'drawOrder', Icon: BringToFrontIcon },
      { id: 'join', Icon: JoinIcon },
      { id: 'fillet', Icon: FilletIcon },
      { id: 'chamfer', Icon: ChamferIcon },
      { id: 'array', Icon: Grid2x2Icon },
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
