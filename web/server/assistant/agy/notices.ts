import { AiError } from '../adapter.ts'
import { problemOf } from './errors.ts'

/**
 * When something fails, `agy` adds why as a piece of the answer of its own, `\n⚠ %s\n`, and ends as usual. A piece may
 * also come without the line breaks. Only a whole piece in one of the program's own forms is taken for that, so a
 * warning that the model writes stays in the answer.
 */
const FRAME = /^(?:\r?\n)?⚠[\uFE0E\uFE0F]? ([\s\S]*?)(?:\r?\n)?$/

const RETRIES = String.raw`(?:\nOutput retries exhausted after \d+ attempts)?`
const EXECUTOR = 'agent executor error: generating and executing: '
const DURATION = String.raw`(?:\d+(?:\.\d+)?[dhms])+`
/** How the quota lines begin. The first words alone are not enough: the whole line has to fit `QUOTA`. */
const LEADS = [
  '(?:Individual|Third-party|Weekly) quota reached',
  '(?:5-hour|Weekly)(?: third-party)?(?: usage| quota)? limit reached',
  '(?:Third-party (?:usage|quota)|Usage|Quota) limit reached',
  'You have exhausted your (?:quota|capacity) on this model',
  "Your organization's prepaid balance is insufficient",
  'Your usage limit has been reached',
  'Your AI credits balance is too low to continue',
].join('|')
const QUOTA = new RegExp(
  `^(?:${LEADS})\\.(?:(?: [^\\n]*)? Resets in ${DURATION}\\.`
  + '| Please upgrade your subscription to increase your limits\\.| Contact your administrator to add funds\\.)?$',
)

/** The other lines that are the program's own, each as a whole. */
const OWN = [
  new RegExp(`^${EXECUTOR}[^\\n]+${RETRIES}$`),
  // A Google API error, whose message can have several lines.
  new RegExp(`^${EXECUTOR}Error \\d{3}, Message: [\\s\\S]+, Status: [A-Z_]+, Details: \\[[^\\n]*\\]${RETRIES}$`),
  /^failed to construct executor: [^\n]+$/,
  /^[A-Z_]+ \(code [45]\d\d\): [^\n]+(?:\n\* [^\n]+)*$/,
  /^request failed (?:\(code [45]\d\d\)|with status [45]\d\d): [^\n]+$/,
  /^request failed with empty body \(code [45]\d\d\)$/,
  /^There was a network issue connecting to the server, please try again\.$/,
  /^Resource has been exhausted \(e\.g\. check quota\)\.$/,
  /^Verification Required$/,
  /^Verify your account to continue(?: using Antigravity)?\.$/,
]

const UNIT_MS: Record<string, number> = { d: 86_400_000, h: 3_600_000, m: 60_000, s: 1000 }

/** When the limit ends, for a line that says how long from now that is. */
function resetsAt(line: string): number | undefined {
  const wait = new RegExp(`Resets in (${DURATION})\\.`).exec(line)?.[1]
  if (!wait) return undefined
  const ms = [...wait.matchAll(/([\d.]+)([dhms])/g)].reduce((sum, [, n, unit]) => sum + Number(n) * UNIT_MS[unit!]!, 0)
  return Math.round(Date.now() + ms)
}

function problemIn(line: string): AiError {
  if (QUOTA.test(line)) return new AiError('AI_LIMIT', 'You have reached the Antigravity quota limit.', resetsAt(line))
  if (line.endsWith(' attempts') && line.includes('exceeded the output token limit')) return new AiError('AI_CUT_OFF', 'The answer of Antigravity was cut off.')
  if (line.includes('blocked by content safety filters')) return new AiError('AI_REFUSED', 'The AI service refused to answer.')
  if (/^Verif|\bVALIDATION_REQUIRED\b/.test(line)) return new AiError('AI_VERIFY', 'Google asks you to verify your account.')
  if (/\bAPI key not valid\b|\bAPI_KEY_[A-Z_]+\b/.test(line)) return new AiError('AI_BAD_KEY', 'Google did not accept the API key.')
  if (/\bunknown model key\b|\bplan model not specified\b|\bUnknown model ID\b/.test(line)) return new AiError('AI_MODEL', 'Antigravity cannot use this model.')
  // The rest, such as the network or an overloaded service, is read as a failure of the whole answer is.
  return problemOf(new Error(line), '')
}

/** The problem that this piece of an answer tells of, when it is one of the program's own and not words of the model. */
export function noticeProblem(piece: string): AiError | undefined {
  const line = FRAME.exec(piece)?.[1]
  if (line === undefined || !(QUOTA.test(line) || OWN.some((form) => form.test(line)))) return undefined
  return problemIn(line)
}
