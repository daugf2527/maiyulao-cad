import assert from 'node:assert/strict'
import { test } from 'node:test'
import { noticeProblem } from './notices.ts'

const EXECUTOR = 'agent executor error: generating and executing: '
const retried = (why: string) => `${EXECUTOR}${why}\nOutput retries exhausted after 4 attempts`

const LINES: [string, string][] = [
  ['Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 2h30m0s.', 'AI_LIMIT'],
  ['5-hour third-party usage limit reached. Switch to Gemini models or wait for your limit to reset. Resets in 3h.', 'AI_LIMIT'],
  ['Third-party quota reached. Resets in 118h52m39s.', 'AI_LIMIT'],
  ['You have exhausted your quota on this model.', 'AI_LIMIT'],
  ["Your organization's prepaid balance is insufficient. Contact your administrator to add funds.", 'AI_LIMIT'],
  ['Your AI credits balance is too low to continue.', 'AI_LIMIT'],
  ['Resource has been exhausted (e.g. check quota).', 'AI_LIMIT'],
  ['RESOURCE_EXHAUSTED (code 429): Too many requests', 'AI_LIMIT'],
  ['Verification Required', 'AI_VERIFY'],
  ['Verify your account to continue.', 'AI_VERIFY'],
  [`${EXECUTOR}Error 403, Message: no, Status: PERMISSION_DENIED, Details: [map[reason:VALIDATION_REQUIRED]]`, 'AI_VERIFY'],
  ['UNAUTHENTICATED (code 401): Request had invalid authentication credentials.', 'AI_SIGNED_OUT'],
  [`${EXECUTOR}Error 400, Message: API key not valid., Status: INVALID_ARGUMENT, Details: [map[]]`, 'AI_BAD_KEY'],
  [`${EXECUTOR}unknown model key MODEL_PLACEHOLDER_M1: model not found`, 'AI_MODEL'],
  ['failed to construct executor: plan model not specified; you must specify a valid model', 'AI_MODEL'],
  [`${EXECUTOR}resolving message[52] media: mediaresolve: request inline media budget exceeded: request media exceeds limit 25165824`, 'AI_TOO_MUCH'],
  [`${EXECUTOR}Error 400, Message: The input token count exceeds the maximum number of tokens allowed, Status: INVALID_ARGUMENT, Details: []`, 'AI_TOO_MUCH'],
  ['request failed (code 413): request too large', 'AI_TOO_MUCH'],
  [retried('A response attempt was discarded because its combined reasoning and output exceeded the output token limit'), 'AI_CUT_OFF'],
  [retried('A response attempt was blocked by content safety filters'), 'AI_REFUSED'],
  [retried('the model gave nothing to use'), 'AI_FAILED'],
  ['There was a network issue connecting to the server, please try again.', 'AI_FAILED'],
  ['UNAVAILABLE (code 503): overloaded', 'AI_FAILED'],
  ['INVALID_ARGUMENT (code 400): * tools[0]: bad\n* tools[1]: missing', 'AI_FAILED'],
  ['request failed with empty body (code 502)', 'AI_FAILED'],
  ['request failed with status 503: Service Unavailable', 'AI_FAILED'],
]

test('each line of the program is its problem, with or without the line breaks', (t) => {
  t.mock.method(console, 'error', () => {})
  for (const [line, code] of LINES) {
    for (const piece of [`\n⚠ ${line}\n`, `⚠ ${line}`, `\r\n⚠\uFE0F ${line}\r\n`]) assert.equal(noticeProblem(piece)?.code, code, piece)
  }
})

test('a limit tells when it ends, when the line says so', (t) => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 })
  assert.equal(noticeProblem('⚠ Individual quota reached. Resets in 2h30m0s.')?.resetsAt, 1_000_000 + 9_000_000)
  assert.equal(noticeProblem('⚠ Weekly quota reached. Resets in 2d.')?.resetsAt, 1_000_000 + 172_800_000)
  assert.equal(noticeProblem('⚠ Usage limit reached.')?.resetsAt, undefined)
})

test('words of the model are not taken for a failure', () => {
  for (const piece of [
    '\n⚠ Check the door widths.\n',
    '⚠ Warning: the quota of parking spaces on this plan is too low.',
    '⚠ Usage limit reached for the corridor, so the room schedule needs a second sheet.',
    '⚠ Weekly quota reached. That is what the note on the drawing says.',
    'The drawing has a quota table. Individual quota reached.',
    '⚠ Verification Required for the fire door on the second floor.',
    'The log said:\n⚠ UNAVAILABLE (code 503): overloaded',
    '> ⚠ Verification Required',
    '```\n⚠ Verification Required\n```',
    '⚠ UNAVAILABLE (code 503): overloaded\n\nThis is what the server showed.',
    '⚠ agent executor error: generating and executing: timeout\nHere is what that line means.',
    '⚠ There was a network issue connecting to the server, please try again. This happens often.',
    '⚠ NOT_FOUND (code 200): not an error',
    'Individual quota reached.',
    '\n\n⚠ Verification Required\n',
  ]) assert.equal(noticeProblem(piece), undefined, piece)
})
