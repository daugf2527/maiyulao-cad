import { createReadStream } from 'node:fs'
import type { Properties } from '../../shared/types.ts'
import { runCli } from '../cli/run.ts'
import { share } from '../documents/jobs.ts'
import { withTemp, type StoredDoc } from '../documents/store.ts'
import { propertyReader } from './dxfProperties.ts'

/** Reads the file in pieces, so the helper can answer other questions in between. */
async function readDxf(file: string, signal: AbortSignal): Promise<Properties> {
  const reader = propertyReader()
  let rest = ''
  let code: number | null = null
  for await (const piece of createReadStream(file, { encoding: 'latin1', highWaterMark: 512 * 1024, signal })) {
    const lines = (rest + String(piece)).split('\n')
    rest = lines.pop()!
    for (const line of lines) {
      const text = line.endsWith('\r') ? line.slice(0, -1) : line
      if (code === null) code = Number(text)
      else {
        if (!reader.take(code, text)) return reader.result
        code = null
      }
    }
  }
  return reader.result
}

/** A DXF is text, so it is bigger than the DWG it comes from: 2 to 8 times in the sample drawings. */
const DXF_GROWTH = 8

/**
 * The colour, line type, line weight and text codes that the objects in Model have themselves. No command of the CLI
 * tells these, but the DXF copy that it writes has them. Remove this and dxfProperties.ts when `query` can answer it.
 */
export const propertiesOf = (doc: StoredDoc, asker: AbortSignal): Promise<Properties> =>
  share(doc.jobs, 'properties', asker, (signal) =>
    withTemp(doc, {
      ext: '.dxf',
      bytes: doc.bytes * (doc.file.endsWith('.dwg') ? DXF_GROWTH : 1),
      // Nobody keeps this copy, so it does not matter what else gets lost in it.
      write: (copy) => runCli(['annotate', doc.file, '--layout=Model', '--no-rotate', '--allow-lossy-dwg', `--out=${copy}`], { signal }),
      read: (copy) => readDxf(copy, signal),
    }),
  )
