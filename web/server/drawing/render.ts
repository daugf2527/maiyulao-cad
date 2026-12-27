import { blankBox } from '../../shared/blankSheet.ts'
import type { Box, Drawing } from '../../shared/types.ts'
import { CliError, runCli, type Json } from '../cli/run.ts'
import { readOutput } from '../documents/files.ts'
import { withTemp, type StoredDoc } from '../documents/store.ts'
import { pictureBox } from './frame.ts'
import { sceneOf } from './scene.ts'
import { hasUnseen } from './unseen.ts'

const isBox = (value: unknown): value is Box =>
  Array.isArray(value) && value.length === 4 && value.every(Number.isFinite)

/** Browsers get slow long before this. `canteen.dwg` with its 48,000 pieces is 2 MB. */
const MAX_PICTURE = 128 * 1024 * 1024

const MODEL = 'Model'
const WIDTH = 1200

/** A picture with nothing on it. `render` has none for an empty sheet, but the person has to draw somewhere. */
export function blankDrawing(units?: Parameters<typeof blankBox>[0]): Drawing {
  const bbox = blankBox(units)
  const height = (WIDTH * bbox[3]) / bbox[2]
  return { layout: MODEL, width: WIDTH, height, bbox, elements: 0, svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${WIDTH} ${height}" width="${WIDTH}" height="${height}"/>` }
}

type Theme = 'color' | 'dark'
/** The picture of a sheet. An empty Model is a blank sheet and not a mistake, because that is where people draw. */
export async function renderDrawing(doc: StoredDoc, sheetArgs: string[], theme: Theme, signal: AbortSignal): Promise<Drawing> {
  try {
    return await renderObjects(doc, sheetArgs, theme, signal)
  } catch (error) {
    if (!(error instanceof CliError) || error.code !== 'EMPTY_DRAWING' || !sheetArgs.includes(`--layout=${MODEL}`)) throw error
    const [{ units }, unseen] = await Promise.all([sceneOf(doc, sheetArgs, signal), hasUnseen(doc, signal)])
    return { ...blankDrawing(units as Parameters<typeof blankBox>[0]), ...(unseen && { unseen }) }
  }
}

async function renderObjects(doc: StoredDoc, sheetArgs: string[], theme: Theme, signal: AbortSignal): Promise<Drawing> {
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
