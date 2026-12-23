import { Hono } from 'hono'
import { CliError } from '../cli/run.ts'
import { addSample, addUpload, listSamples, type Doc } from '../documents/store.ts'

const MAX_UPLOAD = 300 * 1024 * 1024

const summary = ({ id, name }: Doc) => ({ id, name })

export const documentRoutes = new Hono()
  .get('/samples', async (c) => c.json(await listSamples()))
  .post('/samples', async (c) => c.json(summary(await addSample(c.req.query('name') ?? ''))))
  .post('/docs', async (c) => {
    const tooBig = new CliError('FILE_TOO_BIG', 'This file is larger than 300 MB.')
    if (Number(c.req.header('content-length') ?? 0) > MAX_UPLOAD) throw tooBig
    const data = new Uint8Array(await c.req.arrayBuffer())
    if (data.byteLength > MAX_UPLOAD) throw tooBig
    return c.json(summary(await addUpload(c.req.query('name') ?? '', data)))
  })
