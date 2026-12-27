import { HATCH_PATTERNS, JUSTIFIES } from '../../../shared/types.ts'

/** Things that are typed as they are called. */
const asNamed = <T extends string>(names: readonly T[]) => Object.fromEntries(names.map((name): [T, string[]] => [name, [name]])) as Record<T, string[]>

/** What to type for each option of a command, as in AutoCAD. The first one is shown. */
export const OPTION_KEYS = {
  close: ['C', 'CL', 'CLOSE'],
  undo: ['U', 'UNDO'],
  arc: ['A', 'ARC'],
  line: ['L', 'LINE'],
  diameter: ['D', 'DIAMETER'],
  twoPoint: ['2P'],
  threePoint: ['3P'],
  center: ['C', 'CENTER'],
  copy: ['C', 'COPY'],
  reference: ['R', 'REFERENCE'],
  yes: ['Y', 'YES'],
  no: ['N', 'NO'],
  under: ['U', 'UNDER'],
  front: ['F', 'FRONT'],
  back: ['B', 'BACK'],
  rectangular: ['R', 'RECTANGULAR'],
  polar: ['PO', 'POLAR'],
  through: ['T', 'THROUGH'],
  radius: ['R', 'RADIUS'],
  distance: ['D', 'DISTANCE'],
  multiple: ['M', 'MULTIPLE'],
  firstPoint: ['F', 'FIRST'],
  here: ['@'],
  lastPoint: ['@'],
  extents: ['E', 'EXTENTS', 'A', 'ALL'],
  previous: ['P', 'PREVIOUS'],
  all: ['ALL'],
  height: ['H', 'HEIGHT'],
  horizontal: ['H', 'HORIZONTAL'],
  vertical: ['V', 'VERTICAL'],
  aligned: ['G', 'ALIGNED'],
  angular: ['A', 'ANGULAR'],
  text: ['T', 'TEXT'],
  noText: ['N', 'NONE'],
  pattern: ['P', 'PATTERN'],
  scale: ['S', 'SCALE'],
  angle: ['A', 'ANGLE'],
  justify: ['J', 'JUSTIFY'],
  ...asNamed(JUSTIFIES),
  ...asNamed(HATCH_PATTERNS),
} satisfies Record<string, string[]>
export type Option = keyof typeof OPTION_KEYS

/** The option that was typed, if the command offers it now. */
export const optionFor = <T extends Option>(offered: T[], typed: string): T | undefined =>
  offered.find((option) => (OPTION_KEYS[option] as string[]).includes(typed.toUpperCase()))
