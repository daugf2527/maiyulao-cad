import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

// The web package's `engines.node` is the Node.js support matrix. It must be at least as strict as every
// installed dependency's own `engines.node` (jsdom 30+ needs ^22.22.2 || ^24.15.0 || >=26.0.0), so that
// `engine-strict` in .npmrc refuses an unsupported Node.js up front instead of failing later in tests.

type Version = [number, number, number]
type Lane = { low: Version; high: Version | null }

const read = (name: string) => JSON.parse(readFileSync(new URL(`../${name}`, import.meta.url), 'utf8'))

function version(text: string): Version {
  const parts = text.replace(/^v/, '').split('.')
  assert.ok(parts.length <= 3 && parts.every((part) => /^\d+$/.test(part)), `unsupported version "${text}"`)
  const [major, minor = 0, patch = 0] = parts.map(Number)
  return [major, minor, patch]
}

function compare(a: Version, b: Version) {
  return a[0] - b[0] || a[1] - b[1] || a[2] - b[2]
}

/** Parse the `^x.y.z`, `>=x.y.z` and bare-major ranges npm packages use for `engines.node`; anything else fails loudly. */
function lanes(range: string): Lane[] {
  return range.split('||').map((raw) => {
    const part = raw.trim()
    const caret = /^\^\s*(\S+)$/.exec(part)
    if (caret) {
      const low = version(caret[1])
      assert.ok(low[0] > 0, `unsupported caret range "${part}"`)
      return { low, high: [low[0] + 1, 0, 0] }
    }
    const atLeast = /^>=\s*(\S+)$/.exec(part)
    if (atLeast) return { low: version(atLeast[1]), high: null }
    if (/^\d+$/.test(part)) return { low: version(part), high: [Number(part) + 1, 0, 0] }
    assert.fail(`unsupported engines range "${part}" in "${range}"`)
  })
}

/** True when every Node.js version `inner` allows is also allowed by `outer`. */
function within(inner: string, outer: string) {
  const allowed = lanes(outer)
  return lanes(inner).every((lane) =>
    allowed.some(
      (wide) =>
        compare(wide.low, lane.low) <= 0 &&
        (wide.high === null || (lane.high !== null && compare(lane.high, wide.high) <= 0)),
    ),
  )
}

const pkg = read('package.json')
const lock = read('package-lock.json')
const supported: string = pkg.engines?.node

test('declares the Node.js support matrix that jsdom requires', () => {
  assert.equal(supported, '^22.22.2 || ^24.15.0 || >=26.0.0')
  assert.equal(lock.packages[''].engines?.node, supported, 'package-lock.json root engines must match package.json')
  assert.match(readFileSync(new URL('../.npmrc', import.meta.url), 'utf8'), /^engine-strict=true$/m)
})

test('every locked dependency supports every declared Node.js version', () => {
  const tooNarrow: string[] = []
  for (const [path, entry] of Object.entries<{ engines?: { node?: string }; optional?: boolean }>(lock.packages)) {
    const needs = entry.engines?.node
    if (path === '' || !needs || entry.optional) continue
    if (!within(supported, needs)) tooNarrow.push(`${path} needs ${needs}`)
  }
  assert.deepEqual(tooNarrow, [])
})

test('the range check rejects matrices a dependency does not cover', () => {
  // jsdom 31's own range is exactly the declared matrix.
  assert.ok(within(supported, '^22.22.2 || ^24.15.0 || >=26.0.0'))
  assert.ok(within(supported, '^20.19.0 || >=22.12.0'))
  assert.ok(within(supported, '>= 20'))
  assert.ok(within(supported, '20 || >=22'))
  // The old README floor (22.12) would let jsdom 31 install on a Node.js it does not support.
  assert.ok(!within('>=22.12.0', '^22.22.2 || ^24.15.0 || >=26.0.0'))
  assert.ok(!within('^22.22.1 || ^24.15.0 || >=26.0.0', supported))
  assert.ok(!within('^22.22.2 || ^24.14.0 || >=26.0.0', supported))
  assert.ok(!within('^22.22.2 || ^24.15.0 || >=25.0.0', supported))
  assert.ok(!within(supported, '^22.22.2 || ^24.15.0'))
  assert.ok(!within(supported, '^22.23.0 || >=24.15.0'))
  assert.throws(() => lanes('>=22 <27'), /unsupported/)
  assert.throws(() => lanes('~22.22.2'), /unsupported/)
})
