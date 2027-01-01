import { AiError } from '../adapter.ts'
import { AcpRpcError } from './acp.ts'

/**
 * The oldest version that was checked to have our agent and hooks. Its first two numbers are the line that was checked,
 * which the texts of `AI_TOO_NEW` name.
 */
const OLDEST = [1, 5, 25] as const

/**
 * The numbers of a version, without a `v` before them or a pre-release or build after them, such as `-rc1` or `+abc`.
 * Nothing for words that are not a version, which then count as too old.
 */
export function versionParts(version: unknown): number[] {
  const numbers = typeof version === 'string' ? /^\s*v?(\d+(?:\.\d+)*)(?:[-+][0-9A-Za-z.+-]*)?\s*$/i.exec(version)?.[1] : undefined
  return numbers ? numbers.split('.').map(Number) : []
}

export function isTooOld(version: unknown): boolean {
  const parts = versionParts(version)
  const at = OLDEST.findIndex((least, i) => parts[i] !== least)
  return at >= 0 && !((parts[at] ?? 0) > OLDEST[at]!)
}

/**
 * A newer first or second number is not taken until `seal.real.ts` passed with it, because no answer can check on its
 * own that the hook before a tool still holds. A newer third number of the same line is taken.
 */
export function isTooNew(version: unknown): boolean {
  const [major = 0, minor = 0] = versionParts(version)
  return major > OLDEST[0] || (major === OLDEST[0] && minor > OLDEST[1])
}

/** What `agy` 1.5.25 answers to `session/fork` of a session that it does not have. Only that means the chat is lost. */
export const isNoSession = (error: unknown) => error instanceof AcpRpcError && error.code === -32002 && error.message.startsWith('Session not found: ')

/** How `agy` refuses a model or a thinking level. */
export const isRefusedChoice = (error: unknown) => error instanceof AcpRpcError && error.code === -32602

const textOf = (error: unknown) => (error instanceof Error ? error.message : String(error))

export const isSignedOut = (error: unknown) =>
  (error instanceof AcpRpcError && error.code === -32000 && /^authentication required/i.test(error.message))
  || /\b(?:unauthenticated|not (?:signed|logged) in|invalid_grant)\b/i.test(textOf(error))

/** An `agy` that does not know the flags that we start it with. */
export const lacksFlags = (stderr: string) => /flags? provided but not defined/.test(stderr)

/** 429 only as a status: a bare one is also in the time of a log line, such as `12:00:01.429`. */
const LIMIT = /\b(?:quota|rate limit|resource_exhausted|too many requests)\b|\b(?:error|status|code|http)["']?(?: code)?\s*[:=]?\s*429\b/i
const isLimit = (error: unknown) => LIMIT.test(textOf(error))
const isTooMuch = (error: unknown) => /\b(?:context length|token limit|payload too large|request too large|maximum context|maximum number of tokens|inline media budget)\b/i.test(textOf(error))

/** Its words as the terminal may show them: short, and without an email address or a key. */
export const said = (words: string) => words.trim().slice(0, 500)
  .replace(/\S+@\S+/g, '…')
  .replace(/\b(bearer\s+|[\w-]*(?:token|key|secret|password)["']?\s*[=:]\s*["']?)[^\s"',;]+/gi, '$1…')

/** What the page can say about a failed answer. The program's own words stay in the terminal. */
export function problemOf(error: unknown, stderr: string): AiError {
  if (error instanceof AiError) return error
  if (isSignedOut(error)) return new AiError('AI_SIGNED_OUT', 'Antigravity is not signed in.')
  if (isLimit(error)) return new AiError('AI_LIMIT', 'You have reached the Antigravity quota limit.')
  if (isTooMuch(error)) return new AiError('AI_TOO_MUCH', 'Antigravity could not accept these files or the chat is full.')
  if (lacksFlags(stderr)) return new AiError('AI_TOO_OLD', 'This Antigravity is too old.')
  // A program that ended has its last words as the error too.
  const words = textOf(error)
  console.error(`Antigravity: ${[words, words === stderr ? '' : stderr].map(said).filter(Boolean).join('\n')}`)
  return new AiError('AI_FAILED', 'Antigravity stopped without an answer.')
}
