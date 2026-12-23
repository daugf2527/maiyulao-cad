import { getRequestListener } from '@hono/node-server'
import type { Plugin } from 'vite'
import { app } from './app.ts'
import { cleanUp } from './documents/store.ts'

/** Runs the CAD helper inside the page's own dev server, so there is only one program and one port to start. */
export function cadHelper(): Plugin {
  return {
    name: 'maiyulao-cad-helper',
    apply: 'serve',
    configureServer(server) {
      const answer = getRequestListener(app.fetch, { overrideGlobalObjects: false })
      server.middlewares.use((request, response, next) => {
        if (request.url?.startsWith('/api/')) void answer(request, response)
        else next()
      })

      const stop = () => process.exit(0)
      process.once('SIGINT', stop)
      process.once('exit', cleanUp)
      server.httpServer?.once('close', () => {
        process.off('SIGINT', stop)
        process.off('exit', cleanUp)
        cleanUp()
      })
    },
  }
}
