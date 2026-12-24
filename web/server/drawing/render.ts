import type { Box, Drawing } from '../../shared/types.ts'
import { CliError, runCli, type Json } from '../cli/run.ts'
import { readOutput } from '../documents/files.ts'
import { withTemp, type StoredDoc } from '../documents/store.ts'
import { pictureBox } from './frame.ts'

const isBox = (value: unknown): value is Box =>
  Array.isArray(value) && value.length === 4 && value.every(Number.isFinite)

/** Browsers get slow long before this. `canteen.dwg` with its 48,000 pieces is 2 MB. */
const MAX_PICTURE = 128 * 1024 * 1024

export async function renderDrawing(doc: StoredDoc, sheetArgs: string[], theme: 'color' | 'dark', signal: AbortSignal): Promise<Drawing> {
  let info: Json = {}
  const svg = await withTemp(doc, {
    ext: '.svg',
    bytes: doc.bytes,
    write: async (out) => {
      info = await runCli(['render', doc.file, ...sheetArgs, `--theme=${theme}`, `--out=${out}`], { signal })
    },
    read: async (out) => (await readOutput(out, MAX_PICTURE)).toString('utf8'),
  })
  const width = Number(info.width)
  const height = Number(info.height)
  if (!isBox(info.bbox)) throw new CliError('NO_SIZE', 'The size of this drawing could not be read.')
  return {
    layout: String(info.layout),
    width,
    height,
    bbox: pictureBox(info.bbox, width, height),
    elements: Number(info.elements_written),
    svg,
  }
}
