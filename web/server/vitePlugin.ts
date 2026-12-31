import { getRequestListener } from '@hono/node-server'
import type { Plugin } from 'vite'
import { app } from './app.ts'
import { stopChats } from './assistant/chats.ts'
import { cleanUp as deleteDrawings } from './documents/store.ts'

/** Ctrl+C, a program that stops this one, and a closed terminal window. Without these, the copies of drawings would stay. */
const STOP_SIGNALS = ['SIGINT', 'SIGTERM', 'SIGHUP'] as const

function cleanUp() {
  stopChats()
  deleteDrawings()
}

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
      for (const signal of STOP_SIGNALS) process.once(signal, stop)
      process.once('exit', cleanUp)
      server.httpServer?.once('close', () => {
        for (const signal of STOP_SIGNALS) process.off(signal, stop)
        process.off('exit', cleanUp)
        cleanUp()
      })
    },
  }
}
