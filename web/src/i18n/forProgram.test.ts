import assert from 'node:assert/strict'
import { test } from 'node:test'
import { forProgram } from './forProgram.ts'
import { LANGUAGES } from './languages.ts'

/** Every message as text, functions with sample values. */
function texts(value: unknown, path = ''): [string, string][] {
  if (typeof value === 'function') return [[path, String(value(2, 'b'))]]
  if (typeof value === 'string') return [[path, value]]
  return Object.entries(value as object).flatMap(([key, child]) => texts(child, path ? `${path}.${key}` : key))
}

/** Only shown for Claude Code. */
const CLAUDE_ONLY = new Set([
  'ask.plan', 'ask.perUse', 'ask.costHint', 'ask.searchOn', 'ask.ai.missing', 'ask.ai.signedOut', 'ask.ai.ways.plan.name',
  'ask.ai.ways.plan.detail', 'ask.ai.ways.console.name', 'ask.ai.ways.console.detail', 'errors.AI_BILLING',
])
const ofAi = ([path]: [string, string]) => /^(ask|live|errors)\./.test(path)

test('with Antigravity, no text names Claude, in any language', () => {
  for (const [code, { messages }] of Object.entries(LANGUAGES)) {
    const shown = texts(forProgram(messages, 'agy')).filter(ofAi)
    const wrong = shown.filter(([path, text]) => !CLAUDE_ONLY.has(path) && /Claude|Anthropic/.test(text))
    assert.deepEqual(wrong, [], code)
    for (const path of ['errors.AI_CHECK_FAILED', 'errors.AI_NO_PDF']) assert.ok(shown.some(([one]) => one === path), `${code} ${path}`)
    assert.doesNotMatch(forProgram(messages, 'agy').ask.fileKinds, /PDF/, code)
  }
})

test('Claude Code gets the messages as they are', () => {
  for (const { messages } of Object.values(LANGUAGES)) {
    assert.equal(forProgram(messages, 'claude'), messages)
    assert.equal(forProgram(messages), messages)
  }
})
