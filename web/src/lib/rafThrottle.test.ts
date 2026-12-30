import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createRafThrottle } from './rafThrottle.ts'

test('leading fires immediately and coalesces intra-frame calls into one trailing run', () => {
  const prevRaf = globalThis.requestAnimationFrame
  const prevCancel = globalThis.cancelAnimationFrame
  let nextId = 1
  const queue = new Map<number, FrameRequestCallback>()
  globalThis.requestAnimationFrame = (cb) => {
    const id = nextId++
    queue.set(id, cb)
    return id
  }
  globalThis.cancelAnimationFrame = (id) => { queue.delete(id) }
  try {
    let calls = 0
    let latest = 0
    const throttle = createRafThrottle(() => { calls += 1; latest += 10 })
    throttle.schedule()
    assert.equal(calls, 1)
    for (let i = 0; i < 10; i += 1) throttle.schedule()
    assert.equal(calls, 1)
    assert.equal(queue.size, 1)
    const [[id, cb]] = [...queue.entries()]
    queue.delete(id)
    cb(16)
    assert.equal(calls, 2)
    assert.equal(latest, 20)
  } finally {
    globalThis.requestAnimationFrame = prevRaf
    globalThis.cancelAnimationFrame = prevCancel
  }
})

test('flush runs pending work synchronously and cancel drops it', () => {
  const prevRaf = globalThis.requestAnimationFrame
  const prevCancel = globalThis.cancelAnimationFrame
  let nextId = 1
  const queue = new Map<number, FrameRequestCallback>()
  globalThis.requestAnimationFrame = (cb) => { const id = nextId++; queue.set(id, cb); return id }
  globalThis.cancelAnimationFrame = (id) => { queue.delete(id) }
  try {
    let calls = 0
    const throttle = createRafThrottle(() => { calls += 1 })
    throttle.schedule()
    throttle.schedule()
    throttle.flush()
    assert.equal(calls, 2)
    assert.equal(queue.size, 0)

    throttle.schedule()
    throttle.schedule()
    throttle.cancel()
    assert.equal(calls, 3)
    assert.equal(queue.size, 0)
  } finally {
    globalThis.requestAnimationFrame = prevRaf
    globalThis.cancelAnimationFrame = prevCancel
  }
})

test('requestAnimationFrame stub returning 0 stays synchronous without hanging', () => {
  const prevRaf = globalThis.requestAnimationFrame
  globalThis.requestAnimationFrame = () => 0
  try {
    let calls = 0
    const throttle = createRafThrottle(() => { calls += 1 })
    throttle.schedule()
    throttle.schedule()
    throttle.schedule()
    assert.equal(calls, 3)
  } finally {
    globalThis.requestAnimationFrame = prevRaf
  }
})
