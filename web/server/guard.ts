import type { MiddlewareHandler } from 'hono'

const LOCAL_HOSTS = new Set(['localhost', '127.0.0.1', '[::1]'])

function isLocalUrl(value: string): boolean {
  try {
    return LOCAL_HOSTS.has(new URL(value).hostname)
  } catch {
    return false
  }
}

export function isAllowed(headers: { host?: string; origin?: string; client?: string }): boolean {
  if (!headers.host || !isLocalUrl(`http://${headers.host}`)) return false
  if (headers.origin && !isLocalUrl(headers.origin)) return false
  return headers.client === 'web'
}

/**
 * Other websites open in the same browser can send requests to a local server.
 * The Host check stops DNS rebinding. The custom header cannot be sent across
 * origins without a CORS preflight, and this server never approves one.
 */
export const localOnly: MiddlewareHandler = async (c, next) => {
  const allowed = isAllowed({
    host: c.req.header('host'),
    origin: c.req.header('origin'),
    client: c.req.header('x-maiyulao-client'),
  })
  if (!allowed) {
    return c.json({ code: 'FORBIDDEN', message: 'Only the local page can use this server.' }, 403)
  }
  await next()
}
