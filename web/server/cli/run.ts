import { execFile } from 'node:child_process'

const BIN = process.env.MAIYULAO_CAD_BIN ?? 'maiyulao-cad'
const TIMEOUT_MS = 180_000
const MAX_OUTPUT = 512 * 1024 * 1024

export type Json = Record<string, unknown>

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

function parseJson(text: string): Json | null {
  try {
    const value: unknown = JSON.parse(text)
    return value && typeof value === 'object' && !Array.isArray(value) ? (value as Json) : null
  } catch {
    return null
  }
}

/** Runs one CLI command without a shell and returns the JSON it prints. */
export function runCli(args: string[]): Promise<Json> {
  return new Promise((resolve, reject) => {
    execFile(
      BIN,
      [...args, '--json'],
      { timeout: TIMEOUT_MS, maxBuffer: MAX_OUTPUT, windowsHide: true },
      (error, stdout) => {
        if (error && (error as NodeJS.ErrnoException).code === 'ENOENT') {
          reject(new CliError('CLI_MISSING', 'The maiyulao-cad program is not installed.', 503))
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
  })
}
