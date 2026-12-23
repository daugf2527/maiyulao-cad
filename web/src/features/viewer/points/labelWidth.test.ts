import assert from 'node:assert/strict'
import { test } from 'node:test'
import { labelWidth } from './labelWidth.ts'

test('gives Chinese letters more room than Latin ones', () => {
  assert.equal(labelWidth('ab', 10), 26)
  assert.equal(labelWidth('端点', 10), 34)
  assert.equal(labelWidth('5 单位', 10), 46)
})
