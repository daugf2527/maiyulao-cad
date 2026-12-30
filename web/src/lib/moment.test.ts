import assert from 'node:assert/strict'
import { test } from 'node:test'
import { momentText, resetText } from './moment.ts'

const at = new Date(2026, 11, 26, 14, 5).getTime()
const said = (today: Date | string, language: string, when = at) =>
  momentText(when, typeof today === 'string' ? today : today.toDateString(), language)?.short.replace(/\s/g, ' ')

test('a time is short today, and has its date on another day', () => {
  assert.equal(said(new Date(2026, 11, 26, 23), 'en-US'), '2:05 PM')
  assert.equal(said(new Date(2026, 11, 26, 23), 'zh-CN'), '14:05')
  assert.equal(said(new Date(2026, 11, 27), 'en-US'), 'Dec 26, 2:05 PM')
  assert.equal(said(new Date(2026, 11, 27), 'zh-CN'), '12月26日 14:05')
  assert.match(momentText(at, '', 'en-US')!.full, /Saturday, December 26, 2026/)
})

test('the year is there only when it is not this year', () => {
  assert.match(said(new Date(2027, 0, 1), 'en-US')!, /2026/)
  assert.doesNotMatch(said(new Date(2026, 0, 1), 'en-US')!, /2026/)
  // The last minute of a year, seen on the first day of the next.
  const lastMinute = new Date(2026, 11, 31, 23, 59).getTime()
  assert.equal(said(new Date(2027, 0, 1, 0, 1), 'en-US', lastMinute), 'Dec 31, 2026, 11:59 PM')
  assert.equal(said(new Date(2026, 11, 31, 23, 59, 59), 'en-US', lastMinute), '11:59 PM')
  // The first minute of a day is still that day.
  assert.equal(said(new Date(2026, 11, 26, 0, 0), 'en-US', new Date(2026, 11, 26, 0, 0).getTime()), '12:00 AM')
})

test('an unknown today gives the whole date, never only the time', () => {
  assert.match(said('', 'en-US')!, /Dec 26, 2026/)
  assert.match(said('not a date', 'en-US')!, /Dec 26, 2026/)
})

test('years far away are told apart by the whole year, not by its last digits', () => {
  const far = new Date(0)
  far.setFullYear(12026, 11, 26)
  far.setHours(14, 5, 0, 0)
  assert.match(said(new Date(2026, 11, 27), 'en-US', far.getTime())!, /12026/)
  const today = new Date(0)
  today.setFullYear(12026, 11, 27)
  assert.doesNotMatch(said(today, 'en-US', far.getTime())!, /2026/)
})

test('the edges of time a Date can hold still have their text', () => {
  for (const when of [0, -8.64e15, 8.64e15]) {
    const text = momentText(when, new Date(2026, 11, 26).toDateString(), 'en-US')
    assert.ok(text, `${when} is a moment`)
    assert.equal(text.iso, new Date(when).toISOString())
  }
})

test('what is no moment at all shows nothing and never throws', () => {
  for (const when of [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 8.64e15 + 1, -8.64e15 - 1]) {
    assert.equal(momentText(when, new Date(2026, 11, 26).toDateString(), 'en-US'), undefined, String(when))
  }
})

test('a limit ends at a weekday and a time, and an unknown end has no words', () => {
  assert.equal(resetText(new Date(2026, 11, 26, 14, 5).getTime(), 'en-US')?.replace(/\s/g, ' '), 'Sat 2:05 PM')
  assert.equal(resetText(1_800_000_000_000, 'en-US'), new Date(1_800_000_000_000).toLocaleString('en-US', { weekday: 'short', hour: 'numeric', minute: '2-digit' }))
  for (const when of [undefined, 0, Number.NaN, Number.POSITIVE_INFINITY, 8.64e15 + 1, 1e300]) {
    assert.equal(resetText(when, 'en-US'), undefined, String(when))
  }
})
