import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { AiStatus } from '../../../shared/chat.ts'
import { agyTest } from './testing.ts'

const { logs, request } = await agyTest()
const status = async (query = '') => (await (await request(`/assistant${query}`)).json()) as AiStatus
const starts = () => logs().filter((entry) => entry.agyStart).length

test('the page load does not start Antigravity, and only asking for it does', async () => {
  const count = starts()
  const first = await status()
  assert.equal(starts(), count)
  assert.equal(first.programs?.find(({ id }) => id === 'agy')?.state, 'unchecked')
  assert.equal((await status('?program=agy')).state, 'ready')
  assert.ok(starts() > count)
})

test('a status that failed is not "signed out"', async (t) => {
  t.mock.method(console, 'error', () => {})
  for (const [name, value, state] of [
    ['STAND_IN_AGY_STATUS', 'offline', 'failed'],
    ['STAND_IN_AGY_STATUS', 'crash', 'failed'],
    ['STAND_IN_AGY_VERSION', '1.4.0', 'old'],
    ['STAND_IN_AGY_SIGNED_OUT', '1', 'signed-out'],
  ] as const) {
    process.env[name] = value
    assert.equal((await status('?program=agy')).state, state, value)
    delete process.env[name]
  }
})
