import { Hono } from 'hono'
import { removeDoc, summary } from '../documents/store.ts'
import { editDoc } from '../editing/edit.ts'
import { parseEdit } from '../editing/request.ts'
import { bodyOf, docOf } from './request.ts'

/** Changes to a drawing. Each one makes a new version, so undo only has to go back to an older one. */
export const editingRoutes = new Hono()
  .post('/docs/:id/edit', async (c) => {
    const request = parseEdit(await bodyOf(c))
    const { doc, skipped } = await editDoc(docOf(c), request, c.req.raw.signal)
    return c.json({ doc: summary(doc), skipped })
  })
  .delete('/docs/:id', async (c) => {
    await removeDoc(c.req.param('id'))
    return c.json({ ok: true })
  })
