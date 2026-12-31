import assert from 'node:assert/strict'
import { test } from 'node:test'
import { readZoom } from './zoom.ts'

test('ZOOM reads a scale, or where to go', () => {
  assert.deepEqual(['2', '.5x', '2X'].map(readZoom), [2, 0.5, 2])
  assert.deepEqual(['a', 'E', 'p'].map(readZoom), ['all', 'all', 'previous'])
  assert.deepEqual(['0', '-1', 'W', ''].map(readZoom), [null, null, null, null])
})
