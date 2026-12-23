import assert from 'node:assert/strict'
import { test } from 'node:test'
import { isAllowed } from './guard.ts'

test('accepts the local page', () => {
  assert.ok(isAllowed({ host: 'localhost:5173', origin: 'http://localhost:5173', client: 'web' }))
  assert.ok(isAllowed({ host: '127.0.0.1:8787', client: 'web' }))
  assert.ok(isAllowed({ host: '[::1]:5173', client: 'web' }))
})

test('refuses other websites, rebinding hosts and requests without the header', () => {
  assert.ok(!isAllowed({ host: 'localhost:5173', origin: 'https://evil.example', client: 'web' }))
  assert.ok(!isAllowed({ host: 'evil.example:8787', client: 'web' }))
  assert.ok(!isAllowed({ host: 'localhost.evil.example', client: 'web' }))
  assert.ok(!isAllowed({ host: 'localhost:5173', origin: 'null', client: 'web' }))
  assert.ok(!isAllowed({ host: 'localhost:5173' }))
  assert.ok(!isAllowed({ client: 'web' }))
})
