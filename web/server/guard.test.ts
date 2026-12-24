import assert from 'node:assert/strict'
import { test } from 'node:test'
import { isAllowed } from './guard.ts'

const page = { address: '127.0.0.1', host: 'localhost:5173', origin: 'http://localhost:5173', site: 'same-origin', client: 'web' }

test('accepts the local page', () => {
  assert.ok(isAllowed(page))
  assert.ok(isAllowed({ address: '::ffff:127.0.0.1', host: '127.0.0.1:8787', site: 'same-origin', client: 'web' }))
  assert.ok(isAllowed({ address: '::1', host: '[::1]:5173', site: 'same-origin', client: 'web' }))
})

test('refuses other computers, even when they say they are this one', () => {
  for (const address of ['192.168.1.20', '::ffff:192.168.1.20', 'fe80::1', '10.127.0.0', undefined]) {
    assert.ok(!isAllowed({ ...page, address }), address)
  }
})

test('refuses other websites, other local apps, rebinding hosts and requests without the header', () => {
  assert.ok(!isAllowed({ ...page, origin: 'https://evil.example' }))
  assert.ok(!isAllowed({ ...page, origin: 'http://localhost:3000' }))
  assert.ok(!isAllowed({ ...page, origin: 'null' }))
  assert.ok(!isAllowed({ ...page, host: 'evil.example:8787', origin: undefined }))
  assert.ok(!isAllowed({ ...page, host: 'localhost.evil.example', origin: undefined }))
  assert.ok(!isAllowed({ ...page, host: undefined }))
  assert.ok(!isAllowed({ ...page, client: undefined }))
})

test('refuses what the browser itself says is not from this page', () => {
  for (const site of ['cross-site', 'same-site', 'none', '', undefined]) assert.ok(!isAllowed({ ...page, site }), site)
  // A simple request from a website may come without an origin.
  assert.ok(!isAllowed({ ...page, origin: undefined, site: 'cross-site' }))
})
