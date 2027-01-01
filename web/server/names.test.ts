import assert from 'node:assert/strict'
import { test } from 'node:test'
import { isName, MAX_NAME } from './names.ts'

test('a name is any text the CLI can be started with', () => {
  for (const name of ['0', 'Wall', '墙体 标注', 'Plan 😀', 'x'.repeat(MAX_NAME)]) assert.equal(isName(name), true, name)
})

test('control characters, half of an emoji, and empty or too long names are refused', () => {
  for (const name of ['', '  ', 'a\tb', 'a\u0000', 'half \ud83d', '\ude00 half', '😀'.slice(1), 'x'.repeat(MAX_NAME + 1), 7, null, undefined]) {
    assert.equal(isName(name), false, JSON.stringify(name))
  }
})
