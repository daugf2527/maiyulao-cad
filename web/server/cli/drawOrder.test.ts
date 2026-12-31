import assert from 'node:assert/strict'
import { test } from 'node:test'
import { supportsOrder } from './drawOrder.ts'

test('draw order starts with release 12.5.0', () => {
  for (const version of ['12.5.0-pure-rust-acadrust-0.6.9', '12.10.0', '13.0.0']) assert.ok(supportsOrder(version))
  for (const version of ['12.4.0', '12.0.0', '11.9.0', undefined, 'unknown']) assert.ok(!supportsOrder(version))
})
