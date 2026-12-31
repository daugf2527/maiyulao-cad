import type { DrawTool, ScriptTool } from './types.ts'

export type CommandId =
  | DrawTool | ScriptTool | 'undo' | 'redo' | 'distance' | 'pan' | 'zoom' | 'note' | 'save' | 'open' | 'newDrawing'
  | 'grid' | 'gridSnap' | 'ortho' | 'lineWeights' | 'properties' | 'textEdit' | 'help'

/** AutoCAD's names, the short one first. NOTE is the only one that AutoCAD does not have. */
export const COMMANDS: { id: CommandId; names: string[] }[] = [
  { id: 'line', names: ['L', 'LINE'] },
  { id: 'polyline', names: ['PL', 'PLINE'] },
  { id: 'rectangle', names: ['REC', 'RECTANG', 'RECTANGLE'] },
  { id: 'circle', names: ['C', 'CIRCLE'] },
  { id: 'arc', names: ['A', 'ARC'] },
  { id: 'ellipse', names: ['EL', 'ELLIPSE'] },
  { id: 'hatch', names: ['H', 'HATCH', 'BH', 'BHATCH'] },
  { id: 'text', names: ['DT', 'TEXT', 'DTEXT'] },
  { id: 'mtext', names: ['MT', 'T', 'MTEXT'] },
  { id: 'dimension', names: ['DIM'] },
  { id: 'dimLinear', names: ['DLI', 'DIMLIN', 'DIMLINEAR'] },
  { id: 'dimAligned', names: ['DAL', 'DIMALI', 'DIMALIGNED'] },
  { id: 'dimRadius', names: ['DRA', 'DIMRAD', 'DIMRADIUS'] },
  { id: 'dimDiameter', names: ['DDI', 'DIMDIA', 'DIMDIAMETER'] },
  { id: 'dimAngular', names: ['DAN', 'DIMANG', 'DIMANGULAR'] },
  { id: 'leader', names: ['LE', 'QLEADER', 'LEAD', 'LEADER', 'MLD', 'MLEADER'] },
  { id: 'move', names: ['M', 'MOVE'] },
  { id: 'copy', names: ['CO', 'CP', 'COPY'] },
  { id: 'rotate', names: ['RO', 'ROTATE'] },
  { id: 'scale', names: ['SC', 'SCALE'] },
  { id: 'mirror', names: ['MI', 'MIRROR'] },
  { id: 'offset', names: ['O', 'OFFSET'] },
  { id: 'trim', names: ['TR', 'TRIM'] },
  { id: 'extend', names: ['EX', 'EXTEND'] },
  { id: 'break', names: ['BR', 'BREAK'] },
  { id: 'drawOrder', names: ['DR', 'DRAWORDER'] },
  { id: 'join', names: ['J', 'JOIN'] },
  { id: 'fillet', names: ['F', 'FILLET'] },
  { id: 'chamfer', names: ['CHA', 'CHAMFER'] },
  { id: 'array', names: ['AR', 'ARRAY'] },
  { id: 'erase', names: ['E', 'ERASE'] },
  { id: 'properties', names: ['PR', 'PROPS', 'PROPERTIES', 'MO', 'CH'] },
  { id: 'textEdit', names: ['ED', 'TEXTEDIT', 'DDEDIT'] },
  { id: 'undo', names: ['U', 'UNDO'] },
  { id: 'redo', names: ['REDO'] },
  { id: 'distance', names: ['DI', 'DIST'] },
  { id: 'pan', names: ['P', 'PAN'] },
  { id: 'zoom', names: ['Z', 'ZOOM'] },
  { id: 'note', names: ['NOTE'] },
  { id: 'save', names: ['SAVE', 'QSAVE', 'SAVEAS'] },
  { id: 'open', names: ['OPEN'] },
  { id: 'newDrawing', names: ['NEW', 'QNEW'] },
  { id: 'grid', names: ['GRID'] },
  { id: 'gridSnap', names: ['SNAP', 'SN'] },
  { id: 'ortho', names: ['ORTHO'] },
  { id: 'lineWeights', names: ['LW', 'LWEIGHT', 'LWDISPLAY'] },
  { id: 'help', names: ['HELP'] },
]

/** Short names of AutoCAD commands that are not here, such as S for STRETCH. They must not start another command instead. */
const OTHERS = new Set(['ARR', 'B', 'D', 'DL', 'ER', 'EXT', 'FI', 'G', 'GR', 'HE', 'LI', 'MLE', 'OP', 'PA', 'R', 'RE', 'S', 'UN'])
export const isOther = (typed: string) => OTHERS.has(typed.toUpperCase())

/** What to type for a command, as short as it gets. */
export const shortName = (id: CommandId): string => COMMANDS.find((command) => command.id === id)!.names[0]!

export const findCommand = (typed: string): CommandId | null =>
  COMMANDS.find(({ names }) => names.includes(typed.toUpperCase()))?.id ?? null

/** What to offer while someone is typing. An exact short name comes first. */
export function suggest(typed: string): { id: CommandId; name: string }[] {
  const text = typed.toUpperCase()
  if (text === '') return []
  return COMMANDS.flatMap(({ id, names }) => {
    const name = names.find((n) => n === text) ?? names.find((n) => n.startsWith(text))
    return name ? [{ id, name }] : []
  }).sort((a, b) => Number(b.name === text) - Number(a.name === text))
}
