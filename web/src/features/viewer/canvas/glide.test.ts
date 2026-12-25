import assert from 'node:assert/strict'
import { test } from 'node:test'
import { around, glideTo } from './glide.ts'
import type { View } from './view.ts'

const screen = { width: 800, height: 600 }
const view = (x: number, y: number, k: number): View => ({ x, y, k })
const steps = (from: View, to: View) => {
  const { at, duration } = glideTo(from, to, screen)
  return Array.from({ length: 101 }, (_, i) => at(duration * (i / 100)))
}
const middle = ({ x, k }: View) => x + screen.width / 2 / k

test('starts and ends exactly there, and never jumps on the way', () => {
  const ways: [View, View][] = [
    [view(0, 0, 1), view(300, 200, 8)], [view(300, 200, 8), view(0, 0, 1)], [view(0, 0, 4), view(5000, 100, 4)],
    [view(0, 0, 1), view(0, 0, 1)], [view(10, 10, 1), view(-290, -215, 0.5)], [view(0, 0, 1), view(350, 262.5, 8)],
  ]
  for (const [from, to] of ways) {
    const all = steps(from, to)
    assert.equal(all[0], from)
    assert.equal(all.at(-1), to)
    all.slice(1).forEach((now, i) => {
      const before = all[i]!
      assert.ok(Object.values(now).every(Number.isFinite), JSON.stringify(now))
      assert.ok(Math.abs(Math.log(now.k / before.k)) < 0.25)
      assert.ok(Math.abs(middle(now) - middle(before)) * Math.min(now.k, before.k) < screen.width / 4)
    })
  }
})

test('a long way zooms out in the middle, and a short one does not take long', () => {
  const long = steps(view(0, 0, 4), view(5000, 0, 4))
  assert.ok(long[50]!.k < 2.5)
  const near = steps(view(0, 0, 4), view(100, 0, 4))
  assert.ok(near[50]!.k > 3.5, 'a near place needs no detour')
  assert.ok(Math.abs(middle(long[50]!) - 2600) < 50)
  assert.equal(glideTo(view(0, 0, 4), view(5000, 0, 4), screen).duration, 1200)
  assert.equal(glideTo(view(0, 0, 1), view(5, 0, 1), screen).duration, 350)
})

test('everything on the way is in the wide view', () => {
  const [from, to] = [view(0, 0, 4), view(5000, 300, 6)]
  const { wide } = glideTo(from, to, screen)
  for (const { x, k } of steps(from, to)) assert.ok(wide.x <= x + 1 && wide.x + 800 / wide.k >= x + 800 / k - 1)
})

test('the view around two others has both in it', () => {
  const both = around(view(0, 0, 4), view(1000, 500, 2), screen)
  for (const { x, y, k } of [view(0, 0, 4), view(1000, 500, 2)]) {
    assert.ok(both.x <= x && both.y <= y)
    assert.ok(both.x + 800 / both.k >= x + 800 / k && both.y + 600 / both.k >= y + 600 / k)
  }
})
