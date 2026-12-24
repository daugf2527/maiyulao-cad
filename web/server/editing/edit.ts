import { rm } from 'node:fs/promises'
import path from 'node:path'
import { MAX_TARGETS, type EachAction, type EditRequest, type EditTarget } from '../../shared/types.ts'
import { CliError, runCli, type Json } from '../cli/run.ts'
import { createDoc, tempFile, type StoredDoc } from '../documents/store.ts'
import { fingerprint, keepFingerprint } from '../documents/fingerprint.ts'
import { leaveOut } from './leaveOut.ts'
import { additions, curveOperation, eachOperation } from './operations.ts'
import { blamed, explain } from './refusal.ts'

/** Finding what is protected in a large selection takes many runs. After this long, a smaller selection is the better answer. */
const MAX_WAIT_MS = 10_000

/**
 * Makes a new version with the change in it. The CLI refuses a whole edit when it cannot safely change
 * one object, so those objects are left out and reported. The page then says how many, and offers Undo.
 */
async function changeEach(doc: StoredDoc, action: EachAction, targets: EditTarget[], asker: AbortSignal) {
  if (eachOperation(action, targets).length > MAX_TARGETS) throw new CliError('EDIT_TOO_MANY', 'That is too many changes at once.')
  const snapshot_version = await fingerprint(doc, asker)
  const late = AbortSignal.timeout(MAX_WAIT_MS)
  // The first group that fails for another reason also stops the groups beside it.
  const stop = new AbortController()
  let reason: CliError | undefined
  let changed: EditTarget[] = []
  let written: Json = {}

  const write = async (out: string) => {
    const attempt = async (left: EditTarget[], last: boolean) => {
      const file = last ? out : tempFile(doc, path.extname(doc.file))
      const steps = eachOperation(action, left)
      const input = JSON.stringify({ snapshot_version, operations: steps.map((step) => step.operation) })
      // The person's selection alone gets all the time it needs. The limit is for looking for protected objects.
      const signal = AbortSignal.any(reason ? [asker, stop.signal, late] : [asker, stop.signal])
      try {
        const answer = await runCli(['annotate', doc.file, '--edit', '-', `--out=${file}`], { signal, input })
        if (last) written = answer
        return { handles: new Set<string>(), linked: false }
      } catch (error) {
        if (!(error instanceof CliError)) throw error
        const handles = blamed(error.message, steps.map((step) => step.owner))
        if (handles.size === 0) throw explain(error)
        reason = explain(error)
        return { handles, linked: reason.code === 'EDIT_LINKED' }
      } finally {
        if (!last) await rm(file, { force: true })
      }
    }
    try {
      changed = await leaveOut(targets, attempt)
    } catch (error) {
      stop.abort()
      if (late.aborted && !asker.aborted) throw new CliError('EDIT_MOSTLY', 'Too many of these objects are protected.')
      throw error
    }
    if (changed.length === 0) throw targets.length > 1 ? new CliError('EDIT_NONE', 'All of these objects are protected.') : reason!
  }
  const next = await createDoc(doc.name, doc, write)
  keepFingerprint(next, written)
  const done = new Set(changed.map((target) => target.handle_hex))
  return { doc: next, skipped: targets.flatMap(({ handle_hex }) => (done.has(handle_hex) ? [] : [handle_hex])) }
}

/** Makes a new version when everything in the edit belongs together, so the CLI does all of it or nothing. */
async function changeTogether(doc: StoredDoc, operations: object[], signal: AbortSignal) {
  const input = JSON.stringify({ snapshot_version: await fingerprint(doc, signal), operations })
  let written: Json = {}
  try {
    const next = await createDoc(doc.name, doc, async (out) => {
      written = await runCli(['annotate', doc.file, '--edit', '-', `--out=${out}`], { signal, input })
    })
    keepFingerprint(next, written)
    return { doc: next, skipped: [] }
  } catch (error) {
    throw error instanceof CliError ? explain(error) : error
  }
}

export function editDoc(doc: StoredDoc, { action, targets }: EditRequest, asker: AbortSignal) {
  switch (action.op) {
    case 'add':
      return changeTogether(doc, additions(action), asker)
    case 'offset':
    case 'trim':
    case 'extend':
    case 'break':
    case 'join':
    case 'fillet':
    case 'chamfer':
      return changeTogether(doc, [curveOperation(action, targets)], asker)
    default:
      return changeEach(doc, action, targets, asker)
  }
}
