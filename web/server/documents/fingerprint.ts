import { runCli, type Json } from '../cli/run.ts'
import { remember, share } from './jobs.ts'
import type { StoredDoc } from './store.ts'

const KEY = 'fingerprint'

/** The CLI only edits the exact file it was asked about, and checks that with this fingerprint. */
export const fingerprint = (doc: StoredDoc, asker: AbortSignal) =>
  share(doc.jobs, KEY, asker, async (signal) => {
    const answer = await runCli(['query', doc.file, '--layout=Model', '--type=INSERT', '--limit=1'], { signal })
    return String(answer.snapshot_version)
  })

/** Queries and edits print the fingerprint too. Keeping it makes the next edit about a third of a second faster on a big drawing. */
export function keepFingerprint(doc: StoredDoc, answer: Json) {
  if (typeof answer.snapshot_version === 'string') remember(doc.jobs, KEY, answer.snapshot_version)
}
