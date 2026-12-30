import { execFile, type ChildProcess } from 'node:child_process'

/** The person's own CLI. */
export const CLI = process.env.MAIYULAO_CAD_BIN ?? 'maiyulao-cad'
const TIMEOUT_MS = 180_000
const MAX_OUTPUT = 512 * 1024 * 1024

export type Json = Record<string, unknown>
const running = new Set<ChildProcess>()

/** Stops every CLI command at once, for when the helper itself stops. */
export function stopAll() {
  for (const child of running) child.kill('SIGKILL')
}

type RunOptions = { signal?: AbortSignal; input?: string }

/** An error the page can show as it is. `status` is the HTTP status to answer with. */
export class CliError extends Error {
  readonly code: string
  readonly status: 422 | 500 | 503 | 504
  readonly hint?: string

  constructor(code: string, message: string, status: 422 | 500 | 503 | 504 = 422, hint?: string) {
    super(message)
    this.code = code
    this.status = status
    this.hint = hint
  }
}

/** Only an object. Anything else is `null`. */
export function parseJson(text: string): Json | null {
  try {
    const value: unknown = JSON.parse(text)
    return value && typeof value === 'object' && !Array.isArray(value) ? (value as Json) : null
  } catch {
    return null
  }
}

/** Runs one CLI command without a shell and returns the JSON it prints. `signal` stops the program itself. */
export function runCli(args: string[], { signal, input }: RunOptions = {}): Promise<Json> {
  return new Promise((resolve, reject) => {
    const child = execFile(
      CLI,
      [...args, '--json'],
      { timeout: TIMEOUT_MS, maxBuffer: MAX_OUTPUT, windowsHide: true, signal },
      (error, stdout) => {
        if (error && (error as NodeJS.ErrnoException).code === 'ENOENT') {
          reject(new CliError('CLI_MISSING', 'The maiyulao-cad program is not installed.', 503))
          return
        }
        if (error?.name === 'AbortError') {
          reject(new CliError('CANCELLED', 'This was stopped because it is no longer needed.'))
          return
        }
        if (error?.killed) {
          reject(new CliError('TIMEOUT', 'This took too long, so it was stopped.', 504))
          return
        }
        const body = parseJson(stdout)
        if (body && !error && body.ok !== false) {
          resolve(body)
          return
        }
        const text = (value: unknown) => (typeof value === 'string' ? value : undefined)
        reject(
          new CliError(
            text(body?.error_code) ?? 'CLI_FAILED',
            text(body?.message) ?? 'The CAD program could not finish this.',
            body ? 422 : 500,
            text(body?.hint),
          ),
        )
      },
    )
    running.add(child)
    child.once('close', () => running.delete(child))
    // It may end before it has read everything. The answer above then says why, and an error that nobody hears would end the helper.
    child.stdin?.on('error', () => {})
    if (input !== undefined) child.stdin?.end(input)
  })
}
