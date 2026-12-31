import assert from 'node:assert/strict'
import { test } from 'node:test'
import { leaveOut } from './leaveOut.ts'

const targets = Array.from({ length: 20 }, (_, i) => ({ handle_hex: `H${i}`, etype: 'LINE' }))
const names = (list: { handle_hex: string }[]) => list.map((t) => t.handle_hex).sort()

test('one try is enough when nothing is refused', async () => {
  let tries = 0
  const left = await leaveOut(targets, async () => {
    tries += 1
    return { handles: new Set(), linked: false }
  })
  assert.deepEqual([left.length, tries], [20, 1])
})

test('leaves out protected objects, but keeps partners that are far apart', async () => {
  const locked = new Set(['H1', 'H9', 'H10', 'H18'])
  const attempt = async (list: { handle_hex: string }[]) => {
    const has = (name: string) => list.some((t) => t.handle_hex === name)
    const bad = list.find((t) => locked.has(t.handle_hex))
    if (bad) return { handles: new Set([bad.handle_hex]), linked: false }
    // H0 is an outline and H19 is its hatch: the CLI only moves them together.
    if (has('H0') !== has('H19')) return { handles: new Set([has('H0') ? 'H0' : 'H19']), linked: true }
    return { handles: new Set<string>(), linked: false }
  }
  assert.deepEqual(names(await leaveOut(targets, attempt)), names(targets.filter((t) => !locked.has(t.handle_hex))))
  assert.deepEqual(names(await leaveOut(targets.slice(0, 5), attempt)), ['H2', 'H3', 'H4'])
})

test('nothing is left when every object is refused', async () => {
  const left = await leaveOut(targets, async (list) => ({ handles: new Set([list[0]!.handle_hex]), linked: false }))
  assert.deepEqual(left, [])
})
