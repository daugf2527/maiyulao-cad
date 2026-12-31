import assert from 'node:assert/strict'
import { test } from 'node:test'
import { quietClock } from './quietClock.ts'

test('a program that says nothing is given up, but not while the person thinks or right after their reply', ({ mock }) => {
  mock.timers.enable({ apis: ['setTimeout', 'Date'] })
  let [isAsked, askedUntil, gaveUp] = [false, 0, 0]
  const clock = quietClock(100, () => (isAsked ? Date.now() : askedUntil), () => gaveUp++)
  mock.timers.tick(90)
  clock.heard()
  mock.timers.tick(90)
  assert.equal(gaveUp, 0, 'it said something')
  isAsked = true
  mock.timers.tick(1000)
  assert.equal(gaveUp, 0, 'the person thinks')
  isAsked = false
  askedUntil = Date.now()
  mock.timers.tick(99)
  assert.equal(gaveUp, 0, 'it has the whole time again after the reply')
  mock.timers.tick(1)
  assert.equal(gaveUp, 1)
})

test('nothing is given up after the end', ({ mock }) => {
  mock.timers.enable({ apis: ['setTimeout', 'Date'] })
  quietClock(100, () => 0, () => assert.fail('it was stopped')).stop()
  mock.timers.tick(500)
})
