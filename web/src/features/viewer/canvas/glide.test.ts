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

/** Goes along the way as the page does, and paints each picture that is asked for. */
function travel(from: View, to: View, times: number[]) {
  const glide = glideTo(from, to, screen)
  let picture = from
  let pictures = 0
  let [stretched, blank] = [0, 0]
  for (const time of times) {
    const now = glide.at(glide.duration * time)
    const next = glide.pictureFor(now, picture)
    if (next) {
      picture = next
      pictures++
    }
    stretched = Math.max(stretched, now.k / picture.k)
    const [right, bottom] = [now.x + 800 / now.k, now.y + 600 / now.k]
    const out = [picture.x - now.x, picture.y - now.y, right - picture.x - 800 / picture.k, bottom - picture.y - 600 / picture.k]
    blank = Math.max(blank, ...out.map((space) => space * now.k))
  }
  return { pictures, stretched, blank }
}
const smooth = Array.from({ length: 60 }, (_, i) => i / 60)
const ways: [string, View, View][] = [
  ['out', view(2000, 1500, 20), view(0, 0, 1)], ['in', view(0, 0, 1), view(2000, 1500, 20)],
  ['far', view(0, 0, 4), view(5000, 300, 6)], ['out to a corner', view(700, 500, 40), view(-300, -200, 0.5)],
]

test('a picture on the way never leaves an empty edge and is never stretched much', () => {
  for (const [name, from, to] of ways) {
    const { pictures, stretched, blank } = travel(from, to, smooth)
    assert.ok(blank < 1, `${name}: ${blank} px empty`)
    assert.ok(stretched < 3.5, `${name}: stretched ${stretched} times`)
    assert.ok(pictures <= 12, `${name}: ${pictures} pictures`)
  }
})

test('a slow moment on the way does not leave an empty edge', () => {
  for (const [name, from, to] of ways) {
    for (const until of [0.3, 0.5, 0.7, 0.9]) {
      const { stretched, blank } = travel(from, to, smooth.filter((time) => time < 0.2 || time > until))
      assert.ok(blank < 1 && stretched < 3.5, `${name} until ${until}: ${blank} px empty, stretched ${stretched} times`)
    }
  }
})

test('zooming out needs only a few pictures', () => {
  assert.ok(travel(view(2000, 1500, 20), view(0, 0, 1), smooth).pictures <= 6)
})

test('the view around two others has both in it', () => {
  const both = around(view(0, 0, 4), view(1000, 500, 2), screen)
  for (const { x, y, k } of [view(0, 0, 4), view(1000, 500, 2)]) {
    assert.ok(both.x <= x && both.y <= y)
    assert.ok(both.x + 800 / both.k >= x + 800 / k && both.y + 600 / both.k >= y + 600 / k)
  }
})
