import path from 'node:path'
import type { LayerInfo } from '../../shared/types.ts'
import { runCli } from '../cli/run.ts'
import { share } from '../documents/jobs.ts'
import type { StoredDoc } from '../documents/store.ts'

/** `query` only counts layers with something on them. The CLI's script tool also knows the empty ones. `summary` is much faster than `decompile`. */
const script = (file: string) => `return cad.open(${JSON.stringify(path.basename(file))}).summary().layers`

/** Every layer in the file, with its own colour. */
export const layerTable = (doc: StoredDoc, asker: AbortSignal): Promise<LayerInfo[]> =>
  share(doc.jobs, 'layer table', asker, async (signal) => {
    const answer = await runCli(['eval', `--workspace=${path.dirname(doc.file)}`, `--code=${script(doc.file)}`], { signal })
    return (answer.result as LayerInfo[]).map(({ name, color, hidden }) => ({ name, color, hidden }))
  })
