import { Hono } from 'hono'
import { MAX_TARGETS, type EditAction, type EditRequest, type EditTarget, type Vec } from '../../shared/types.ts'
import { CliError } from '../cli/run.ts'
import { removeDoc, summary } from '../documents/store.ts'
import { editDoc } from '../editing/edit.ts'
import { docOf } from './request.ts'

const isVec = (value: unknown): value is Vec => Array.isArray(value) && value.length === 2 && value.every(Number.isFinite)

function parseAction(value: Partial<Record<'op' | 'delta', unknown>> | undefined): EditAction | null {
  if (value?.op === 'delete') return { op: 'delete' }
  if ((value?.op === 'move' || value?.op === 'copy') && isVec(value.delta)) return { op: value.op, delta: value.delta }
  return null
}

function parseTargets(value: unknown): EditTarget[] {
  if (!Array.isArray(value)) return []
  return value.flatMap((item: Partial<EditTarget> | null) =>
    typeof item?.handle_hex === 'string' && /^[0-9A-F]{1,16}$/i.test(item.handle_hex) && typeof item.etype === 'string'
      ? [{ handle_hex: item.handle_hex, etype: item.etype, block: typeof item.block === 'string' ? item.block : undefined }]
      : [],
  )
}

/** Changes to a drawing. Each one makes a new version, so undo only has to go back to an older one. */
export const editingRoutes = new Hono()
  .post('/docs/:id/edit', async (c) => {
    const body = await c.req.json<Partial<EditRequest>>()
    const action = parseAction(body.action)
    const targets = parseTargets(body.targets)
    if (!action || targets.length === 0) throw new CliError('BAD_EDIT', 'That change is not valid.')
    if (targets.length > MAX_TARGETS) throw new CliError('EDIT_TOO_MANY', 'That is too many objects for one change.')
    const { doc, skipped } = await editDoc(docOf(c), { action, targets }, c.req.raw.signal)
    return c.json({ doc: summary(doc), skipped })
  })
  .delete('/docs/:id', async (c) => {
    await removeDoc(c.req.param('id'))
    return c.json({ ok: true })
  })
