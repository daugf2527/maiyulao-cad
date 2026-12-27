import { readFile, rm, writeFile } from 'node:fs/promises'
import path from 'node:path'
import { NEW_UNITS, type NewUnits } from '../../shared/blankSheet.ts'
import { CliError, runCli } from '../cli/run.ts'
import { createDoc, type StoredDoc } from './store.ts'

/** The same name that AutoCAD gives. */
const NAME = 'Drawing1.dwg'
/** About how big an empty drawing is. */
const BYTES = 32 * 1024
/** For the text of dimensions: 2.5 mm on paper at 1:100, and 3/32 of an inch at 1/8" = 1'-0". The page and the AI use it for other text too. */
const TEXT_HEIGHT: Record<NewUnits, number> = { mm: 250, in: 9 }
/** AutoCAD's colour numbers, and line weights in hundredths of a millimeter. */
const LAYERS = [
  { name: 'Wall', color: 7, lineweight: 50 },
  { name: 'Door', color: 30, lineweight: 25 },
  { name: 'Window', color: 4, lineweight: 25 },
  { name: 'Furniture', color: 9, lineweight: 18 },
  { name: 'Dimension', color: 3, lineweight: 18 },
  { name: 'Text', color: 2, lineweight: 25 },
]

export function unitsOf(value: unknown): NewUnits {
  const units = NEW_UNITS.find((known) => known === value)
  if (!units) throw new CliError('BAD_REQUEST', 'A new drawing needs a unit.')
  return units
}

/** The group codes of DIMTIH and DIMTOH in a dimension style, and their names in the header. */
const LEVEL = new Set(['73', '74'])
const LEVEL_NAMES = new Set(['$DIMTIH', '$DIMTOH'])

/**
 * Turns the numbers of upright sizes along their line, as architects write them and as in ISO-25. The CLI only makes styles
 * with level ones, and has no setting for it, but it keeps what a DXF says. Remove this when `--create` can set it.
 */
export function withTurnedNumbers(dxf: string): string {
  const lines = dxf.split('\n')
  let isStyle = false
  let isHeader = false
  for (let i = 0; i + 1 < lines.length; i += 2) {
    const [code, value] = [lines[i]!.trim(), lines[i + 1]!.trim()]
    if (code === '0') isStyle = value === 'DIMSTYLE'
    if (code === '9') isHeader = LEVEL_NAMES.has(value)
    if ((isStyle && LEVEL.has(code)) || (isHeader && code === '70')) lines[i + 1] = lines[i + 1]!.replace('1', '0')
  }
  return lines.join('\n')
}

/** An empty drawing. The CLI makes none without an object, so it makes one with a line and then deletes that line. */
export const addNew = (units: NewUnits, signal?: AbortSignal): Promise<StoredDoc> =>
  createDoc(NAME, { bytes: BYTES, isNew: true }, async (file) => {
    const [text, first] = ['first.dxf', 'first.dwg'].map((name) => path.join(path.dirname(file), name)) as [string, string]
    const write = (args: string[], input: object) => runCli(['annotate', ...args], { signal, input: JSON.stringify(input) })
    const line = { type: 'line', from: [0, 0], to: [1, 0] }
    await write(['--create', '-', `--out=${text}`], { units, dimension_height: TEXT_HEIGHT[units], layers: LAYERS, entities: [line] })
    await writeFile(text, withTurnedNumbers(await readFile(text, 'latin1')), 'latin1')
    await runCli(['annotate', text, '--layer=0', `--out=${first}`], { signal })
    const { snapshot_version, entities } = await runCli(['query', first, '--layout=Model', '--limit=1'], { signal })
    const [made] = entities as { handle_hex: string; etype: string }[]
    await write([first, '--edit', '-', `--out=${file}`], { snapshot_version, operations: [{ op: 'delete', handle_hex: made!.handle_hex, etype: made!.etype }] })
    await Promise.all([rm(text), rm(first)])
  })
