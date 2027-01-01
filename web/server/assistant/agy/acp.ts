import type { ChildProcess } from 'node:child_process'
import { parseJson, type Json } from '../../cli/run.ts'
import { linesOf } from '../lines.ts'
import { stopAgyProgram } from './program.ts'

export class AcpRpcError extends Error {
  readonly code: number
  readonly data?: unknown

  constructor(code: number, message: string, data?: unknown) {
    super(message)
    this.code = code
    this.data = data
  }
}

type Handlers = {
  onNotification?: (method: string, params: Json) => void
  onRequest?: (method: string, params: Json) => Promise<unknown>
  onHeard?: () => void
}

/** Minimal JSON-RPC 2.0 client over stdio for `agy acp`. */
export class AcpClient {
  private readonly child: ChildProcess
  private readonly handlers: Handlers
  private readonly pending = new Map<number, { resolve: (value: Json) => void; reject: (error: Error) => void }>()
  private seq = 1
  private closed = false
  /** Why the program can no longer answer: it exited, closed its output or never started. */
  private ended?: Error
  private stderr = ''
  private spawnError?: Error
  private readonly reading: Promise<void>

  constructor(child: ChildProcess, handlers: Handlers = {}) {
    this.child = child
    this.handlers = handlers
    child.stderr?.on('data', (chunk: Buffer) => {
      this.stderr = (this.stderr + chunk.toString()).slice(-4000)
    })
    child.once('error', (error) => {
      this.spawnError = error
      this.failAll(error)
    })
    child.once('exit', (code, signal) => {
      this.failAll(this.spawnError ?? new Error(this.stderr || `agy acp exited (${code ?? signal ?? 'unknown'})`))
    })
    this.reading = this.readLoop()
  }

  get lastStderr() {
    return this.stderr
  }

  get error() {
    return this.spawnError
  }

  /** False when the message could not be handed to the program. */
  private write(message: object): boolean {
    if (this.closed || this.ended || !this.child.stdin || this.child.stdin.destroyed || !this.child.stdin.writable) return false
    this.child.stdin.write(`${JSON.stringify(message)}\n`)
    return true
  }

  /** Rejects what waits now, and every request after it, which no program is left to answer. */
  private failAll(error: Error) {
    this.ended ??= error
    for (const { reject } of this.pending.values()) reject(error)
    this.pending.clear()
  }

  private async readLoop() {
    if (!this.child.stdout) return
    try {
      for await (const line of linesOf(this.child.stdout)) {
        this.handlers.onHeard?.()
        const msg = parseJson(line)
        if (!msg) continue
        // Server response to our RPC request.
        if (typeof msg.id === 'number' && !('method' in msg) && this.pending.has(msg.id)) {
          const entry = this.pending.get(msg.id)!
          this.pending.delete(msg.id)
          if (msg.error && typeof msg.error === 'object') {
            const err = msg.error as { code?: number; message?: string; data?: unknown }
            entry.reject(new AcpRpcError(typeof err.code === 'number' ? err.code : -32000, String(err.message ?? 'ACP error'), err.data))
          } else {
            entry.resolve((msg.result ?? {}) as Json)
          }
          continue
        }
        // Server-to-client request (e.g. `session/request_permission`).
        if (typeof msg.method === 'string' && msg.id !== undefined) {
          const { id, method } = msg
          const params = (msg.params && typeof msg.params === 'object' ? msg.params : {}) as Json
          void this.handleServerRequest(id as number | string, method, params)
          continue
        }
        // Server notification (e.g. `session/update`).
        if (typeof msg.method === 'string') {
          const params = (msg.params && typeof msg.params === 'object' ? msg.params : {}) as Json
          this.handlers.onNotification?.(msg.method, params)
        }
      }
    } finally {
      this.failAll(this.spawnError ?? new Error(this.stderr || 'agy acp closed stdout'))
    }
  }

  private async handleServerRequest(id: number | string, method: string, params: Json) {
    if (!this.handlers.onRequest) {
      this.write({ jsonrpc: '2.0', id, error: { code: -32601, message: `Unsupported client method: ${method}` } })
      return
    }
    try {
      const result = await this.handlers.onRequest(method, params)
      this.write({ jsonrpc: '2.0', id, result })
    } catch (error) {
      const message = error instanceof Error ? error.message : 'Request failed'
      this.write({ jsonrpc: '2.0', id, error: { code: -32000, message } })
    }
  }

  rpc(method: string, params: object, timeoutMs?: number): Promise<Json> {
    if (this.closed) return Promise.reject(new Error('ACP client is closed'))
    if (this.ended) return Promise.reject(this.ended)
    const id = this.seq++
    return new Promise<Json>((resolve, reject) => {
      const timer = timeoutMs ? setTimeout(() => {
        if (!this.pending.delete(id)) return
        reject(new Error(`ACP timeout on ${method}`))
      }, timeoutMs) : undefined
      this.pending.set(id, {
        resolve: (value) => {
          if (timer) clearTimeout(timer)
          resolve(value)
        },
        reject: (error) => {
          if (timer) clearTimeout(timer)
          reject(error)
        },
      })
      if (this.write({ jsonrpc: '2.0', id, method, params })) return
      // Nobody reads it any more, so no answer can come.
      this.pending.get(id)?.reject(this.ended ?? new Error(this.stderr || 'agy acp does not read its input'))
      this.pending.delete(id)
    })
  }

  notify(method: string, params: object) {
    this.write({ jsonrpc: '2.0', method, params })
  }

  async close() {
    this.closed = true
    this.child.stdout?.resume()
    await stopAgyProgram(this.child)
    await this.reading.catch(() => {})
    // Also when the program was gone before, and nothing that it left behind settles what still waits.
    this.failAll(new Error('ACP client is closed'))
  }
}
