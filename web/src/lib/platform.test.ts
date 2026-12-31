import assert from 'node:assert/strict'
import { test } from 'node:test'
import { keysFor, osFrom } from './platform.ts'

test('reads the system from the browser name', () => {
  assert.equal(osFrom('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/26.0 Safari/605.1.15'), 'mac')
  assert.equal(osFrom('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/140.0.0.0 Safari/537.36'), 'windows')
  assert.equal(osFrom('Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0'), 'linux')
})

test('names the keys as each system does', () => {
  assert.deepEqual(keysFor('mac').search, ['⌘', 'K'])
  assert.deepEqual(keysFor('windows').search, ['Ctrl', 'K'])
  assert.deepEqual(keysFor('mac').snap, ['fn', 'F3'])
  assert.deepEqual(keysFor('linux').snap, ['F3'])
})
