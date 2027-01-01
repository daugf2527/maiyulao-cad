import path from 'node:path'
import { MAX_TARGETS, type DimStyle, type EachAction, type EditRequest, type EditTarget } from '../../shared/types.ts'
import { CliError, type Json } from '../cli/run.ts'
import { createDoc, withTemp, type StoredDoc } from '../documents/store.ts'
import { fingerprint, keepFingerprint } from '../documents/fingerprint.ts'
import { canOrder } from '../cli/drawOrder.ts'
import { leaveOut } from './leaveOut.ts'
import { additions, curveOperation, eachOperation, needsMoreThan } from './operations.ts'
import { runEdit } from './runEdit.ts'
import { blamed, explain } from './refusal.ts'

/** Finding what is protected in a large selection takes many runs. After this long, a smaller selection is the better answer. */
const MAX_WAIT_MS = 10_000

/**
 * Makes a new version with the change in it. The CLI refuses a whole edit when it cannot safely change
 * one object, so those objects are left out and reported. The page then says how many, and offers Undo.
 */
async function changeEach(doc: StoredDoc, action: EachAction, targets: EditTarget[], asker: AbortSignal) {
  if (needsMoreThan(MAX_TARGETS, action, targets)) throw new CliError('EDIT_TOO_MANY', 'That is too many changes at once.')
  const snapshot_version = await fingerprint(doc, asker)
  const late = AbortSignal.timeout(MAX_WAIT_MS)
  // The first group that fails for another reason also stops the groups beside it.
  const stop = new AbortController()
  let reason: CliError | undefined
  let changed: EditTarget[] = []
  let written: Json = {}

  const write = async (out: string) => {
    const attempt = async (left: EditTarget[], last: boolean) => {
      const steps = eachOperation(action, left)
      const input = { snapshot_version, operations: steps.map((step) => step.operation) }
      // The person's selection alone gets all the time it needs. The limit is for looking for protected objects.
      const signal = AbortSignal.any(reason ? [asker, stop.signal, late] : [asker, stop.signal])
      try {
        const edit = (file: string) => runEdit(doc.file, file, input, signal)
        if (last) written = await edit(out)
        else await withTemp(doc, { ext: path.extname(doc.file), bytes: doc.bytes, write: edit, read: async () => {} })
        return { handles: new Set<string>(), linked: false }
      } catch (error) {
        if (!(error instanceof CliError)) throw error
        const handles = blamed(error.message, steps.map((step) => step.owner))
        if (handles.size === 0) throw explain(error)
        reason = explain(error)
        return { handles, linked: reason.code === 'EDIT_LINKED' }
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
export async function writeTogether(doc: StoredDoc, operations: object[], signal: AbortSignal, newStyles: DimStyle[] = []): Promise<StoredDoc> {
  const dimension_styles = newStyles.map(({ name, height, decimals }) => ({ name, text_height: height, decimals }))
  const input = { snapshot_version: await fingerprint(doc, signal), operations, ...(newStyles.length > 0 && { dimension_styles }) }
  let written: Json = {}
  try {
    const next = await createDoc(doc.name, doc, async (out) => {
      written = await runEdit(doc.file, out, input, signal)
      // Repeating Front on the top object must not take an Undo step. A hatch also
      // reports a draw_order result, but the addition itself always counts.
      const { changes } = written
      if (Array.isArray(changes) && changes.length === 1 && changes[0]?.op === 'draw_order' && changes[0].changed === false) {
        throw new CliError('EDIT_SAME_ORDER', 'These objects are already in that order.')
      }
    })
    keepFingerprint(next, written)
    return next
  } catch (error) {
    throw error instanceof CliError ? explain(error) : error
  }
}
const changeTogether = async (...edit: Parameters<typeof writeTogether>) => ({ doc: await writeTogether(...edit), skipped: [] })

export async function editDoc(doc: StoredDoc, { action, targets }: EditRequest, asker: AbortSignal) {
  switch (action.op) {
    case 'add': {
      const order = action.shapes.some((shape) => shape.type === 'hatch') && await canOrder(asker)
      return changeTogether(doc, additions(action, order), asker)
    }
    case 'draw_order':
      if (!(await canOrder(asker))) throw new CliError('EDIT_NEEDS_DRAW_ORDER', 'Draw order requires maiyulao-cad 12.5.0 or newer.')
      return changeTogether(doc, [curveOperation(action, targets)], asker)
    case 'offset':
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
