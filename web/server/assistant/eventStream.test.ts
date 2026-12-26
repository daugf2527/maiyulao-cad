import assert from 'node:assert/strict'
import { text } from 'node:stream/consumers'
import { mock, test } from 'node:test'
import type { ChatEvent } from '../../shared/chat.ts'
import { eventStream } from './eventStream.ts'

const word: ChatEvent = { type: 'text', text: 'word' }
const line = `${JSON.stringify(word)}\n`

test('an event that comes after the end is dropped', async () => {
  let send: (event: ChatEvent) => void = () => {}
  const answer = eventStream(async (tell) => {
    send = tell
    tell(word)
  }, 1000)
  assert.equal(await text(answer), line)
  assert.doesNotThrow(() => send(word))
})

test('nothing is sent when nobody reads, and the work hears of it', async () => {
  let send: (event: ChatEvent) => void = () => {}
  let signal: AbortSignal | undefined
  let finish = () => {}
  const reader = eventStream((tell, left) => {
    [send, signal] = [tell, left]
    return new Promise<void>((resolve) => (finish = resolve))
  }, 1000).getReader()
  send(word)
  await reader.read()
  assert.equal(signal?.aborted, false)
  await reader.cancel()
  assert.equal(signal?.aborted, true)
  assert.doesNotThrow(() => send(word))
  finish()
})

test('a stream that breaks without a word stops the work, and no error comes out', async () => {
  const broken = mock.method(ReadableStreamDefaultController.prototype, 'enqueue', () => {
    throw new TypeError('Invalid state: Controller is already closed')
  })
  let signal: AbortSignal | undefined
  const answer = eventStream(async (send, left) => {
    signal = left
    assert.doesNotThrow(() => send(word))
    assert.equal(left.aborted, true)
    send(word)
  }, 1000)
  assert.equal(broken.mock.callCount(), 1)
  broken.mock.restore()
  assert.equal(signal?.aborted, true)
  void answer.cancel()
})

test('an empty line comes now and then, until the end', async () => {
  const answer = eventStream(() => new Promise((resolve) => setTimeout(resolve, 100)), 20)
  assert.match(await text(answer), /^\n{2,5}$/)
})
