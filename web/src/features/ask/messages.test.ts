import assert from 'node:assert/strict'
import { test } from 'node:test'
import { MAX_KEPT_FILE_BYTES, hasEvictedFiles, resend, trimFileMemory, type Message } from './messages.ts'
import type { Attached } from './readFile.ts'

const MB = 1024 * 1024

const file = (name: string, size: number, data = 'payload', preview?: string): Attached => ({
  id: name,
  name,
  type: preview ? 'image/png' : 'application/pdf',
  size,
  data,
  ...(preview && { preview }),
})

const message = (id: number, files: Attached[], more: Partial<Message> = {}): Message => ({
  id,
  turn: `turn-${id}`,
  service: 'Anthropic',
  question: `Q${id}`,
  text: `Q${id}`,
  mentions: [],
  files,
  parts: [],
  state: 'done',
  sentAt: id * 1000,
  ...more,
})

test('trimFileMemory keeps recent turns within the 30 MB budget unchanged', () => {
  assert.equal(MAX_KEPT_FILE_BYTES, 30 * MB)
  const all = [
    message(1, [file('a.pdf', 15 * MB)]),
    message(2, [file('b.pdf', 15 * MB)]),
  ]
  const trimmed = trimFileMemory(all)
  assert.equal(trimmed, all)
  assert.equal(hasEvictedFiles(trimmed[0]!), false)
  assert.equal(hasEvictedFiles(trimmed[1]!), false)
})

test('trimFileMemory drops data on older turns past 30 MB while keeping names and thumbnails', () => {
  const thumb = 'data:image/jpeg;base64,thumb'
  const all = [
    message(1, [file('tiny.txt', 100, 'hi')]),
    message(2, [file('plan.png', 15 * MB, 'img-data', thumb)]),
    message(3, [file('spec.pdf', 15 * MB, 'pdf-2')]),
    message(4, [file('notes.pdf', 10 * MB, 'pdf-3')]),
  ]
  const trimmed = trimFileMemory(all)
  assert.notEqual(trimmed, all)
  // Turn 4 (10 MB) + Turn 3 (15 MB) = 25 MB <= 30 MB kept; Turn 2 (15 MB) pushes over 30 MB so Turn 2 and older Turn 1 are evicted.
  assert.equal(hasEvictedFiles(trimmed[0]!), true)
  assert.equal(trimmed[0]!.files[0]!.name, 'tiny.txt')
  assert.equal(trimmed[0]!.files[0]!.data, '')
  assert.equal(hasEvictedFiles(trimmed[1]!), true)
  assert.deepEqual(trimmed[1]!.files[0], { id: 'plan.png', name: 'plan.png', type: 'image/png', size: 15 * MB, data: '', preview: thumb })
  assert.equal(trimmed[2], all[2])
  assert.equal(trimmed[3], all[3])
})

test('trimFileMemory strips nothing while the old messages can come back, and never a running turn', () => {
  const backup = [message(2, [file('old.pdf', 15 * MB, 'old-data')])]
  const running = message(2, [file('new.pdf', 15 * MB, 'new-data')], { state: 'running', replaced: backup })
  const all = [
    message(1, [file('first.pdf', 20 * MB, 'first-data')]),
    running,
  ]
  const trimmed = trimFileMemory(all)
  assert.equal(trimmed, all)
  const begun = { ...running, replaced: undefined }
  const after = trimFileMemory([all[0]!, begun])
  assert.equal(after[0]!.files[0]!.data, '')
  assert.equal(after[1], begun)
})

test('resend refuses Try again on evicted files but allows Edit with replacement files', () => {
  const evicted = message(1, [file('old.pdf', 15 * MB, '')])
  const choice = { service: 'Anthropic' }
  const unchanged = [evicted]
  assert.equal(resend(unchanged, 1, choice), unchanged)
  const edited = resend(unchanged, 1, choice, { question: 'Q1 edited', text: 'Q1 edited', mentions: [], files: [] })
  assert.equal(edited[0]!.state, 'running')
  assert.deepEqual(edited[0]!.files, [])
})
