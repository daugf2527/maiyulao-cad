import type { HttpBindings } from '@hono/node-server'
import type { MiddlewareHandler } from 'hono'

const LOCAL_HOSTS = new Set(['localhost', '127.0.0.1', '[::1]'])

function isLocalUrl(value: string): boolean {
  try {
    return LOCAL_HOSTS.has(new URL(value).hostname)
  } catch {
    return false
  }
}

/** IPv4 addresses can also come written as IPv6. */
const isThisComputer = (address: string) => address === '::1' || /^(::ffff:)?127\./.test(address)

type Caller = { address?: string; host?: string; origin?: string; site?: string; client?: string }

export function isAllowed({ address, host, origin, site, client }: Caller): boolean {
  if (!address || !isThisComputer(address)) return false
  if (!host || !isLocalUrl(`http://${host}`)) return false
  if (origin && origin !== `http://${host}`) return false
  return site === 'same-origin' && client === 'web'
}

/**
 * Another computer can write any header it likes, so its address is what counts.
 * Other websites and local apps open in the same browser can send requests to a local server.
 * The Host check stops DNS rebinding, and the origin must be this page with its own port. The custom header cannot be sent across
 * origins without a CORS preflight, and this server never approves one. Every browser that can show this page also says
 * itself where a request comes from (Sec-Fetch-Site), and a website cannot change that.
 *
 * This is for a computer that one person uses. A program that runs here can write all of these headers itself, also when
 * another person of a shared computer started it. The README says so.
 */
export const localOnly: MiddlewareHandler<{ Bindings: Partial<HttpBindings> }> = async (c, next) => {
  const allowed = isAllowed({
    address: c.env?.incoming?.socket.remoteAddress,
    host: c.req.header('host'),
    origin: c.req.header('origin'),
    site: c.req.header('sec-fetch-site'),
    client: c.req.header('x-maiyulao-client'),
  })
  if (!allowed) {
    return c.json({ code: 'FORBIDDEN', message: 'Only the local page can use this server.' }, 403)
  }
  await next()
}
