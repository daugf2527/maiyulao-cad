import { randomBytes, timingSafeEqual } from 'node:crypto'
import { once } from 'node:events'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import type { AddressInfo } from 'node:net'
import { text } from 'node:stream/consumers'
import type { AiTool } from '../../shared/chat.ts'
import { CliError, parseJson, type Json } from '../cli/run.ts'
import { limited } from '../documents/files.ts'
import type { ToolDoor } from './adapter.ts'

export type Tool = {
  name: AiTool
  description: string
  inputSchema: Json
  /** Waits for the person. The AI program hears that it still runs, or it would give up. */
  waits?: boolean
  /** Not for the AI, only for the program it runs in. */
  isHidden?: boolean
  /**
   * Gives the answer for the AI. An error it throws is told to the AI, which can then try something else.
   * `gone` tells that nobody waits for the answer any more.
   */
  run: (input: Json, gone: AbortSignal) => Promise<string>
}

const MAX_REQUEST = 1024 * 1024
const ALIVE_MS = 15_000
const VERSION = '2025-06-18'

function sameKey(sent: string | undefined, key: string): boolean {
  const [a, b] = [Buffer.from(sent ?? ''), Buffer.from(`Bearer ${key}`)]
  return a.length === b.length && timingSafeEqual(a, b)
}

/**
 * The AI program reaches our tools here, over the Model Context Protocol. It is a server of its own on a random port,
 * open only while an answer is made, so the page's own address never answers a program. A browser always names the page
 * that sends a request, and the AI program never does.
 */
export async function openDoor(tools: Tool[]): Promise<ToolDoor & { close: () => void }> {
  const key = randomBytes(32).toString('hex')

  const answer = async ({ method, params }: Json, gone: AbortSignal): Promise<Json> => {
    const { name, arguments: input, protocolVersion } = (params ?? {}) as Json
    if (method === 'initialize') {
      return { protocolVersion: typeof protocolVersion === 'string' ? protocolVersion : VERSION, capabilities: { tools: {} }, serverInfo: { name: 'maiyulao-web', version: '1' } }
    }
    if (method === 'tools/list') return { tools: tools.map(({ name, description, inputSchema }) => ({ name, description, inputSchema })) }
    const tool = method === 'tools/call' && tools.find((one) => one.name === name)
    if (!tool) return Promise.reject(new Error('Not here.'))
    try {
      return { content: [{ type: 'text', text: await tool.run((input ?? {}) as Json, gone) }] }
    } catch (error) {
      const said = error instanceof CliError ? error.message : 'This did not work.'
      return { content: [{ type: 'text', text: said }], isError: true }
    }
  }

  const waiting = new Map<string | number, AbortController>()
  const handle = async (request: IncomingMessage, response: ServerResponse) => {
    const send = (status: number, body?: Json) =>
      response.writeHead(status, body && { 'content-type': 'application/json' }).end(body && JSON.stringify(body))
    const { authorization, origin, 'sec-fetch-site': site } = request.headers
    if (origin || site || !sameKey(authorization, key)) return send(404)
    if (request.method !== 'POST') return send(405)
    const body = parseJson(await text(limited(request, MAX_REQUEST, () => new CliError('REQUEST_TOO_BIG', 'Too much.'))))
    if (!body) return send(400)
    // A message without a number is only news, such as "initialized".
    if (body.id === undefined) {
      if (body.method === 'notifications/cancelled') {
        const id = (body.params as Json | undefined)?.requestId
        if (typeof id === 'number' || typeof id === 'string') waiting.get(id)?.abort()
      }
      return send(202)
    }
    const { id } = body
    const gone = new AbortController()
    response.once('close', () => gone.abort())
    const isLong = body.method === 'tools/call' && tools.some(({ name, waits }) => waits && name === (body.params as Json | undefined)?.name)
    if (isLong) {
      if ((typeof id !== 'string' && typeof id !== 'number') || waiting.has(id)) return send(400)
      waiting.set(id, gone)
      const say = (message: Json) => response.write(`event: message\ndata: ${JSON.stringify({ jsonrpc: '2.0', ...message })}\n\n`)
      const { progressToken } = ((body.params as Json)._meta ?? {}) as Json
      let progress = 0
      const alive = setInterval(() => {
        if (progressToken === undefined) response.write(': waiting\n\n')
        else say({ method: 'notifications/progress', params: { progressToken, progress: ++progress } })
      }, ALIVE_MS)
      response.once('close', () => clearInterval(alive))
      response.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' }).flushHeaders()
      const result = await answer(body, gone.signal).finally(() => waiting.delete(id))
      if (!gone.signal.aborted) say({ id, result })
      response.end()
      return
    }
    await answer(body, gone.signal).then(
      (result) => send(200, { jsonrpc: '2.0', id, result }),
      () => send(200, { jsonrpc: '2.0', id, error: { code: -32601, message: 'Not here.' } }),
    )
  }

  const server = createServer((request, response) => void handle(request, response).catch(() => response.destroy()))
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  return {
    url: `http://127.0.0.1:${(server.address() as AddressInfo).port}/`,
    key,
    names: tools.filter(({ isHidden }) => !isHidden).map(({ name }) => name),
    close: () => {
      server.close()
      server.closeAllConnections()
    },
  }
}
