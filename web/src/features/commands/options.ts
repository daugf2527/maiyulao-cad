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
} satisfies Record<string, string[]>
export type Option = keyof typeof OPTION_KEYS

/** The option that was typed, if the command offers it now. */
export const optionFor = <T extends Option>(offered: T[], typed: string): T | undefined =>
  offered.find((option) => (OPTION_KEYS[option] as string[]).includes(typed.toUpperCase()))
