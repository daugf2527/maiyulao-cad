import { Hono, type Context } from 'hono'
import { EXPORT_KINDS, MAX_NOTES, type ExportKind, type NoteText } from '../../shared/types.ts'
import { CliError } from '../cli/run.ts'
import { askOnce, getDoc } from '../documents/store.ts'
import { exportDoc, exportRedline } from '../exports/export.ts'
import { bodyOf, docOf, layoutOf, nameOf, sheetArgs } from './request.ts'

function fileResponse(file: Awaited<ReturnType<typeof exportDoc>>) {
  return new Response(file.data, {
    headers: {
      'content-type': file.type,
      'content-disposition': `attachment; filename*=UTF-8''${encodeURIComponent(file.fileName)}`,
    },
  })
}

const isExportKind = (value: unknown): value is ExportKind => EXPORT_KINDS.includes(value as ExportKind)

function parseNotes(value: unknown): NoteText[] {
  if (!Array.isArray(value)) return []
  if (value.length > MAX_NOTES) throw new CliError('TOO_MANY_NOTES', 'Up to 1,000 notes can be saved at a time.')
  return value.flatMap((item: Partial<NoteText> | null) =>
    item && Number.isFinite(item.x) && Number.isFinite(item.y) && typeof item.message === 'string'
      ? [{ x: Number(item.x), y: Number(item.y), message: item.message.slice(0, 500) }]
      : [],
  )
}

const versions = (c: Context) => ({
  before: getDoc(c.req.query('before') ?? ''),
  after: getDoc(c.req.query('after') ?? ''),
})

/** Downloads, and the comparison of two versions. */
export const fileRoutes = new Hono()
  .post('/docs/:id/export', async (c) => {
    const body = await bodyOf(c)
    if (!isExportKind(body.kind)) throw new CliError('BAD_EXPORT', 'That export type is not supported.')
    const options = { layout: nameOf(body.layout ?? 'auto'), notes: parseNotes(body.notes), includeAudit: body.includeAudit === true }
    return fileResponse(await exportDoc(docOf(c), body.kind, options, c.req.raw.signal))
  })
  .get('/diff', async (c) => {
    const { before, after } = versions(c)
    return c.json(await askOnce(after, ['diff', before.file, after.file, ...sheetArgs(c)], c.req.raw.signal))
  })
  .post('/diff/pdf', async (c) => {
    const { before, after } = versions(c)
    return fileResponse(await exportRedline(before, after, layoutOf(c), c.req.raw.signal))
  })
