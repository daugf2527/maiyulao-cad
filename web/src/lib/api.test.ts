import assert from 'node:assert/strict'
import { test } from 'node:test'
import { en } from '../i18n/en.ts'
import { api, ApiError, errorText } from './api.ts'

test('many objects are asked for in several requests, because a server refuses a long address', async () => {
  const handles = Array.from({ length: 4096 }, (_, i) => (0x10000 + i).toString(16).toUpperCase())
  const urls: string[] = []
  globalThis.fetch = (async (url: string) => {
    urls.push(url)
    const asked = new URL(url, 'http://localhost').searchParams.get('handles')!.split(',')
    return Response.json({ units: 'mm', truncated: false, entities: asked.map((handle_hex) => ({ handle_hex })) })
  }) as typeof fetch
  const found = await api.objects('one', 'Model', handles)
  assert.deepEqual(found.entities.map(({ handle_hex }) => handle_hex), handles)
  assert.equal(found.units, 'mm')
  // Node takes 16 KB for the address and all headers together.
  assert.ok(urls.length > 1 && urls.every((url) => url.length < 10_000), String(urls.map((url) => url.length)))
  urls.length = 0
  await api.objects('one', 'Model', [])
  await api.objects('one', 'Model', ['A1'])
  assert.equal(urls.length, 2)
})

test('a problem of Antigravity is told in its words', () => {
  const problem = new ApiError('AI_NOT_SEALED', 'x')
  assert.match(errorText(problem, en), /Claude Code/)
  problem.program = 'agy'
  assert.doesNotMatch(errorText(problem, en), /Claude/)
  assert.match(errorText(problem, en), /Antigravity/)
})
