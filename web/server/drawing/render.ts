import { readFile, rm } from 'node:fs/promises'
import type { Box, Drawing } from '../../shared/types.ts'
import { CliError, runCli } from '../cli/run.ts'
import { tempFile, type StoredDoc } from '../documents/store.ts'
import { pictureBox } from './frame.ts'

const isBox = (value: unknown): value is Box =>
  Array.isArray(value) && value.length === 4 && value.every(Number.isFinite)

export async function renderDrawing(doc: StoredDoc, sheetArgs: string[], theme: 'color' | 'dark', signal: AbortSignal): Promise<Drawing> {
  const out = tempFile(doc, '.svg')
  try {
    const info = await runCli(['render', doc.file, ...sheetArgs, `--theme=${theme}`, `--out=${out}`], { signal })
    const width = Number(info.width)
    const height = Number(info.height)
    if (!isBox(info.bbox)) throw new CliError('NO_SIZE', 'The size of this drawing could not be read.')
    return {
      layout: String(info.layout),
      width,
      height,
      bbox: pictureBox(info.bbox, width, height),
      elements: Number(info.elements_written),
      svg: await readFile(out, 'utf8'),
    }
  } finally {
    await rm(out, { force: true })
  }
}
