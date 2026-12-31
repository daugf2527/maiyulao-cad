import { Hono } from 'hono'
import { CliError } from '../cli/run.ts'
import { limited } from '../documents/files.ts'
import { addNew, unitsOf } from '../documents/newDrawing.ts'
import { addSample, addUpload, checkFileName, listSamples, summary } from '../documents/store.ts'

const MAX_UPLOAD = 300 * 1024 * 1024

export const documentRoutes = new Hono()
  .get('/samples', async (c) => c.json(await listSamples()))
  .post('/samples', async (c) => c.json(summary(await addSample(c.req.query('name') ?? ''))))
  .post('/docs/new', async (c) => c.json(summary(await addNew(unitsOf(c.req.query('units')), c.req.raw.signal))))
  .post('/docs', async (c) => {
    const name = c.req.query('name') ?? ''
    checkFileName(name)
    const tooBig = () => new CliError('FILE_TOO_BIG', 'This file is larger than 300 MB.')
    // The length is only what the sender says, and it can be missing. It keeps room and saves a useless upload, but the real bytes are counted.
    const length = c.req.header('content-length') ?? ''
    const bytes = /^\d+$/.test(length) ? Number(length) : MAX_UPLOAD
    if (bytes > MAX_UPLOAD) throw tooBig()
    return c.json(summary(await addUpload(name, bytes, limited(c.req.raw.body, MAX_UPLOAD, tooBig))))
  })
