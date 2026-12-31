import path from 'node:path'
import { runCli } from '../cli/run.ts'
import { share } from '../documents/jobs.ts'
import type { StoredDoc } from '../documents/store.ts'

const script = (file: string) => `return cad.open(${JSON.stringify(path.basename(file))}, {layout: 'Model'}).rawEntities({include_hidden: true, limit: 1}).length`

/**
 * Whether a Model without a picture has something in it all the same: on a hidden layer, from a file that is missing, or
 * of a kind that the CLI cannot draw. The other commands only count what is visible.
 */
export const hasUnseen = (doc: StoredDoc, asker: AbortSignal): Promise<boolean> =>
  share(doc.jobs, 'unseen', asker, async (signal) =>
    Number((await runCli(['eval', `--workspace=${path.dirname(doc.file)}`, `--code=${script(doc.file)}`], { signal })).result) > 0,
  )
