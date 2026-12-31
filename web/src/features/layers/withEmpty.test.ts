import assert from 'node:assert/strict'
import { test } from 'node:test'
import { withEmpty } from './withEmpty.ts'

test('empty layers come after those with something on them, and each layer is there once', () => {
  const all = ['0', 'Wall', 'Door'].map((name) => ({ name, color: 7, hidden: false }))
  assert.deepEqual(withEmpty([{ layer: 'Door', count: 4 }], all), [{ layer: 'Door', count: 4 }, { layer: '0', count: 0 }, { layer: 'Wall', count: 0 }])
  assert.deepEqual(withEmpty([{ layer: 'Of a sheet', count: 1 }], []), [{ layer: 'Of a sheet', count: 1 }])
})
