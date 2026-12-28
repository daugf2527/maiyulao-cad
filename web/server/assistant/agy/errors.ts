import { AiError } from '../adapter.ts'
import { AcpRpcError } from './acp.ts'

/** The oldest version that was checked to have our agent and hooks. */
const OLDEST = [1, 5, 25] as const

export function isTooOld(version: unknown): boolean {
  const parts = typeof version === 'string' ? version.split('.').map(Number) : []
  const at = OLDEST.findIndex((least, i) => parts[i] !== least)
  return at >= 0 && !((parts[at] ?? 0) > OLDEST[at]!)
}

const textOf = (error: unknown) => (error instanceof Error ? error.message : String(error))

export const isSignedOut = (error: unknown) =>
  (error instanceof AcpRpcError && error.code === -32000 && /^authentication required/i.test(error.message))
  || /\b(?:unauthenticated|not (?:signed|logged) in|invalid_grant)\b/i.test(textOf(error))

/** An `agy` that does not know the flags that we start it with. */
export const lacksFlags = (stderr: string) => /flags? provided but not defined/.test(stderr)

const isLimit = (error: unknown) => /\b(?:quota|rate limit|resource_exhausted|too many requests|429)\b/i.test(textOf(error))
const isTooMuch = (error: unknown) => /\b(?:context length|token limit|payload too large|maximum context)\b/i.test(textOf(error))

/** What the page can say about a failed answer. The program's own words stay in the terminal. */
export function problemOf(error: unknown, stderr: string): AiError {
  if (error instanceof AiError) return error
  if (isSignedOut(error)) return new AiError('AI_SIGNED_OUT', 'Antigravity is not signed in.')
  if (isLimit(error)) return new AiError('AI_LIMIT', 'You have reached the Antigravity quota limit.')
  if (isTooMuch(error)) return new AiError('AI_TOO_MUCH', 'Antigravity could not accept these files or the chat is full.')
  if (lacksFlags(stderr)) return new AiError('AI_TOO_OLD', 'This Antigravity is too old.')
  console.error(`Antigravity: ${textOf(error)}\n${stderr}`)
  return new AiError('AI_FAILED', 'Antigravity stopped without an answer.')
}
