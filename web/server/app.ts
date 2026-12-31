import { Hono } from 'hono'
import { CliError } from './cli/run.ts'
import { localOnly } from './guard.ts'
import { assistantRoutes } from './routes/assistant.ts'
import { documentRoutes } from './routes/documents.ts'
import { editingRoutes } from './routes/editing.ts'
import { fileRoutes } from './routes/files.ts'
import { sheetRoutes } from './routes/sheet.ts'

export const app = new Hono().basePath('/api')

/** The browser must believe the type of an answer, and never guess it from the content. */
app.use('*', async (c, next) => {
  await next()
  c.header('X-Content-Type-Options', 'nosniff')
})
app.use('*', localOnly)

app.onError((error, c) => {
  if (error instanceof CliError) {
    return c.json({ code: error.code, message: error.message, hint: error.hint }, error.status)
  }
  if (c.req.raw.signal.aborted) return c.json({ code: 'CANCELLED', message: 'This was stopped because it is no longer needed.' }, 422)
  console.error(error)
  return c.json({ code: 'SERVER_ERROR', message: 'Something went wrong in the local helper.' }, 500)
})

app.route('/', assistantRoutes)
app.route('/', documentRoutes)
app.route('/', editingRoutes)
app.route('/', fileRoutes)
app.route('/docs/:id', sheetRoutes)
