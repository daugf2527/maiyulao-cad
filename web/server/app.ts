import { Hono } from 'hono'
import { CliError } from './cli/run.ts'
import { localOnly } from './guard.ts'
import { documentRoutes } from './routes/documents.ts'
import { editingRoutes } from './routes/editing.ts'
import { fileRoutes } from './routes/files.ts'
import { sheetRoutes } from './routes/sheet.ts'

export const app = new Hono().basePath('/api')

app.use('*', localOnly)

app.onError((error, c) => {
  if (error instanceof CliError) {
    return c.json({ code: error.code, message: error.message, hint: error.hint }, error.status)
  }
  console.error(error)
  return c.json({ code: 'SERVER_ERROR', message: 'Something went wrong in the local helper.' }, 500)
})

app.route('/', documentRoutes)
app.route('/', editingRoutes)
app.route('/', fileRoutes)
app.route('/docs/:id', sheetRoutes)
