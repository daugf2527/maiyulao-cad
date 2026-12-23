import { Hono, type Context } from 'hono'
import { CliError, runCli } from '../cli/run.ts'
import { askOnce, remember } from '../documents/store.ts'
import { renderDrawing } from '../drawing/render.ts'
import { snapGeometry, type CliEntity } from '../drawing/snapGeometry.ts'
import { docOf, layoutOf, sheetArgs } from './request.ts'

const ONE_POINT = 200
const WHOLE_AREA = 5000

/** Passes one CLI question straight through and remembers the answer. */
const ask = (command: string, extra: (c: Context) => string[] = () => []) => async (c: Context) => {
  const doc = docOf(c)
  return c.json(await askOnce(doc, [command, doc.file, ...sheetArgs(c), ...extra(c)]))
}

function boxOf(c: Context): string {
  const box = (c.req.query('bbox') ?? '').split(',').map(Number)
  if (box.length !== 4 || !box.every(Number.isFinite)) throw new CliError('BAD_POINT', 'That point is not valid.')
  return `--bbox=${box.join(',')}`
}

/** Everything the page can ask about one sheet of one drawing. */
export const sheetRoutes = new Hono()
  .get('/inspect', ask('inspect'))
  .get('/layers', ask('query', () => ['--group-by=layer']))
  .get('/measure', ask('measure'))
  .get('/rooms', ask('measure', () => ['--rooms', '--limit=0']))
  .get('/audit', ask('audit'))
  .get('/instances', ask('measure', (c) => ['--instances', `--block=${c.req.query('block') ?? ''}`, '--limit=2000']))
  .get('/search', async (c) => {
    const text = c.req.query('text')?.trim()
    return text ? ask('query', () => [`--text=${text}`, '--limit=40'])(c) : c.json({ total: 0, hits: [] })
  })
  .get('/at', async (c) => {
    const limit = c.req.query('many') ? WHOLE_AREA : ONE_POINT
    return c.json(
      await runCli(['query', docOf(c).file, ...sheetArgs(c), boxOf(c), `--limit=${limit}`, '--include-points']),
    )
  })
  .get('/snap', async (c) => {
    const doc = docOf(c)
    const geometry = await remember(doc, `snap ${layoutOf(c)}`, async () => {
      const answer = await runCli(['query', doc.file, ...sheetArgs(c), '--limit=0', '--include-points'])
      return snapGeometry(answer.entities as CliEntity[])
    })
    return c.json(geometry)
  })
  .get('/drawing', async (c) =>
    c.json(await renderDrawing(docOf(c), sheetArgs(c), c.req.query('theme') === 'light' ? 'color' : 'dark')),
  )
