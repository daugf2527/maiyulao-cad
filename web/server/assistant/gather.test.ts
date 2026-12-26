import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { ChatEvent } from '../../shared/chat.ts'
import { gather } from './gather.ts'

test('words are gathered, and everything else comes at once but after them', (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const sent: ChatEvent[] = []
  const push = gather((event) => sent.push(event))
  const write = (words: string) => words.split('').forEach((text) => push({ type: 'text', text }))
  write('Hello')
  t.mock.timers.tick(49)
  assert.deepEqual(sent, [])
  t.mock.timers.tick(1)
  assert.deepEqual(sent.splice(0), [{ type: 'text', text: 'Hello' }])
  write('One')
  push({ type: 'step-end', id: 1, failed: false })
  write('Two')
  push({ type: 'end' })
  t.mock.timers.tick(1000)
  assert.deepEqual(sent, [{ type: 'text', text: 'One' }, { type: 'step-end', id: 1, failed: false }, { type: 'text', text: 'Two' }, { type: 'end' }])
})
