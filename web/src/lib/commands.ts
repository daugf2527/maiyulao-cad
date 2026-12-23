export type CommandId =
  | 'move' | 'copy' | 'erase' | 'undo' | 'redo' | 'distance' | 'pan' | 'zoom' | 'note' | 'save' | 'open' | 'ortho' | 'help'

/** AutoCAD's names, the short one first. NOTE is the only one that AutoCAD does not have. */
export const COMMANDS: { id: CommandId; names: string[] }[] = [
  { id: 'move', names: ['M', 'MOVE'] },
  { id: 'copy', names: ['CO', 'CP', 'COPY'] },
  { id: 'erase', names: ['E', 'ERASE'] },
  { id: 'undo', names: ['U', 'UNDO'] },
  { id: 'redo', names: ['REDO'] },
  { id: 'distance', names: ['DI', 'DIST'] },
  { id: 'pan', names: ['P', 'PAN'] },
  { id: 'zoom', names: ['Z', 'ZOOM'] },
  { id: 'note', names: ['NOTE'] },
  { id: 'save', names: ['SAVE', 'QSAVE', 'SAVEAS'] },
  { id: 'open', names: ['OPEN'] },
  { id: 'ortho', names: ['ORTHO'] },
  { id: 'help', names: ['HELP'] },
]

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
