import { Hono, type Context } from 'hono'
import type { Box } from '../../shared/types.ts'
import { canOrder } from '../cli/drawOrder.ts'
import { CliError } from '../cli/run.ts'
import { askOnce } from '../documents/store.ts'
import { layerTable } from '../drawing/layerTable.ts'
import { propertiesOf } from '../drawing/properties.ts'
import { renderDrawing } from '../drawing/render.ts'
import { objectsIn, sceneOf } from '../drawing/scene.ts'
import { MAX_NAME } from '../names.ts'
import { docOf, nameOf, sheetArgs } from './request.ts'

const ONE_POINT = 200
/** Far more than a normal drawing has. It only keeps an extreme one from filling the browser's memory. */
const WHOLE_AREA = 100_000
/** More than fit in the address of a request that the browser and this server accept. */
const MAX_HANDLES = 4096

/** Passes one CLI question straight through and remembers the answer. */
const ask = (command: string, extra: (c: Context) => string[] = () => []) => async (c: Context) => {
  const doc = docOf(c)
  return c.json(await askOnce(doc, [command, doc.file, ...sheetArgs(c), ...extra(c)], c.req.raw.signal))
}

function boxOf(c: Context): Box {
  const box = (c.req.query('bbox') ?? '').split(',').map(Number)
  if (box.length !== 4 || !box.every(Number.isFinite)) throw new CliError('BAD_POINT', 'That point is not valid.')
  return box as Box
}

/** Everything the page can ask about one sheet of one drawing. */
export const sheetRoutes = new Hono()
  .get('/inspect', ask('inspect'))
  .get('/layers', ask('query', () => ['--group-by=layer']))
  .get('/layer-table', async (c) => c.json(await layerTable(docOf(c), c.req.raw.signal)))
  .get('/properties', async (c) => c.json(await propertiesOf(docOf(c), c.req.raw.signal)))
  .get('/measure', ask('measure'))
  .get('/rooms', ask('measure', () => ['--rooms', '--limit=0']))
  .get('/audit', ask('audit'))
  .get('/instances', ask('measure', (c) => ['--instances', `--block=${nameOf(c.req.query('block'))}`, '--limit=2000']))
  .get('/search', async (c) => {
    // Pasted text can have a tab or a line end in it, and the CLI cannot be started with some control characters.
    const text = c.req.query('text')?.replace(/\p{Cc}/gu, ' ').trim().slice(0, MAX_NAME)
    return text ? ask('query', () => [`--text=${text}`, '--limit=40'])(c) : c.json({ total: 0, hits: [] })
  })
  .get('/at', async (c) => {
    const scene = await sceneOf(docOf(c), sheetArgs(c), c.req.raw.signal)
    return c.json(objectsIn(scene, boxOf(c), c.req.query('many') ? WHOLE_AREA : ONE_POINT))
  })
  .get('/objects', async (c) => {
    const { units, objects } = await sceneOf(docOf(c), sheetArgs(c), c.req.raw.signal)
    const handles = (c.req.query('handles') ?? '').split(',', MAX_HANDLES)
    return c.json({ units, entities: handles.flatMap((handle) => objects.get(handle) ?? []), truncated: false })
  })
  .get('/snap', async (c) => c.json((await sceneOf(docOf(c), sheetArgs(c), c.req.raw.signal)).snap))
  .get('/drawing', async (c) => {
    const { signal } = c.req.raw
    const [drawing, supported] = await Promise.all([
      renderDrawing(docOf(c), sheetArgs(c), c.req.query('theme') === 'light' ? 'color' : 'dark', signal),
      canOrder(signal),
    ])
    return c.json({ ...drawing, canOrder: supported })
  })
