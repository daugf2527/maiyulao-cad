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

/**
 * The lanes of `range` as disjoint, non-touching spans: overlapping lanes and lanes where one ends at the
 * next one's floor (`^26 || >=27` is one open span from 26.0.0) are joined, so a dependency that writes
 * one span in pieces is read the same as one that writes it whole.
 */
function spans(range: string): Lane[] {
  const merged: Lane[] = []
  for (const lane of [...lanes(range)].sort((a, b) => compare(a.low, b.low))) {
    const last = merged.at(-1)
    if (last && (last.high === null || compare(lane.low, last.high) <= 0)) {
      if (last.high !== null && (lane.high === null || compare(lane.high, last.high) > 0)) last.high = lane.high
    } else merged.push({ low: lane.low, high: lane.high })
  }
  return merged
}

/** True when every Node.js version `inner` allows is also allowed by `outer`. */
function within(inner: string, outer: string) {
  const allowed = spans(outer)
  return lanes(inner).every((lane) =>
    allowed.some(
      (wide) =>
        compare(wide.low, lane.low) <= 0 &&
        (wide.high === null || (lane.high !== null && compare(lane.high, wide.high) <= 0)),
    ),
  )
}

/** True when Node.js `v` is inside `range`. */
function allows(range: string, v: Version) {
  return lanes(range).some((lane) => compare(lane.low, v) <= 0 && (lane.high === null || compare(v, lane.high) < 0))
}

/** The `node:` matrix list of one top-level job in ci.yml; the job must install `matrix.node`. */
function nodeMatrix(workflow: string, job: string): string[] {
  const start = workflow.indexOf(`\n  ${job}:\n`)
  assert.ok(start >= 0, `ci.yml has no "${job}" job`)
  const rest = workflow.slice(start + job.length + 5)
  const end = rest.search(/\n  [A-Za-z0-9_-]+:\n/)
  const body = end < 0 ? rest : rest.slice(0, end)
  const list = /^\s+node:\s*\[([^\]]*)\]\s*$/m.exec(body)
  assert.ok(list, `"${job}" job has no node matrix`)
  assert.match(body, /node-version:\s*\$\{\{\s*matrix\.node\s*\}\}/, `"${job}" must install matrix.node`)
  return list[1].split(',').map((item) => item.trim().replace(/^["']|["']$/g, '')).filter(Boolean)
}

/**
 * What the CI matrix misses of `range`: an entry outside it (a bare major counts as its x.0.0, so "22" is
 * below a 22.22.2 floor), a bounded lane whose exact floor is not an entry, or an open lane with no entry
 * in its floor's major (a bare major there installs the newest release of it).
 */
function gaps(matrix: string[], range: string): string[] {
  const found: string[] = []
  for (const entry of matrix) if (!allows(range, version(entry))) found.push(`${entry} is outside ${range}`)
  for (const lane of lanes(range)) {
    const floor = lane.low.join('.')
    const covered = matrix.some((entry) =>
      lane.high === null ? version(entry)[0] === lane.low[0] && allows(range, version(entry)) : compare(version(entry), lane.low) === 0 && /^\d+\.\d+\.\d+$/.test(entry),
    )
    if (!covered) found.push(lane.high === null ? `no lane for >=${floor}` : `floor ${floor} is not tested`)
  }
  return found
}

const pkg = read('package.json')
const lock = read('package-lock.json')
const supported: string = pkg.engines?.node
const workflow = readFileSync(new URL('../../.github/workflows/ci.yml', import.meta.url), 'utf8')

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

test('CI runs the web jobs on every declared Node.js lane', () => {
  for (const job of ['web', 'web-cli']) assert.deepEqual(gaps(nodeMatrix(workflow, job), supported), [], job)
})

test('the CI lane check catches a matrix that drifts from engines', () => {
  assert.deepEqual(gaps(['22.22.2', '24.15.0', '26'], supported), [])
  assert.deepEqual(gaps(['22.22.2', '26'], supported), ['floor 24.15.0 is not tested'])
  // A bare "22" resolves to the newest 22.x, so the 22.22.2 floor would never run.
  assert.deepEqual(gaps(['22', '24.15.0', '26'], supported), ['22 is outside ' + supported, 'floor 22.22.2 is not tested'])
  assert.deepEqual(gaps(['22.22.2', '24.15.0', '25'], supported), ['25 is outside ' + supported, 'no lane for >=26.0.0'])
  assert.deepEqual(gaps(['22.22.2', '24.15.0', '26.0.0'], supported), [])
  assert.deepEqual(gaps(['22.22.1', '24.15.0', '26'], supported), ['22.22.1 is outside ' + supported, 'floor 22.22.2 is not tested'])
  // The pre-fix workflow pinned a single "22" and never installed matrix.node.
  const pinned = workflow.replace(/node-version: \$\{\{ matrix\.node \}\}/g, 'node-version: "22"')
  assert.throws(() => nodeMatrix(pinned, 'web'), /must install matrix\.node/)
  const unmatrixed = workflow.replace(/\n\s+node: \[[^\]]*\]/g, '')
  assert.throws(() => nodeMatrix(unmatrixed, 'web-cli'), /no node matrix/)
  assert.throws(() => nodeMatrix(workflow, 'web-missing'), /no "web-missing" job/)
})

test('the range check rejects matrices a dependency does not cover', () => {
  // jsdom 31's own range is exactly the declared matrix.
  assert.ok(within(supported, '^22.22.2 || ^24.15.0 || >=26.0.0'))
  assert.ok(within(supported, '^20.19.0 || >=22.12.0'))
  assert.ok(within(supported, '>= 20'))
  assert.ok(within(supported, '20 || >=22'))
  // A dependency may write one span in pieces; touching or overlapping lanes count as one span.
  assert.ok(within(supported, '^22.22.2 || ^24.15.0 || ^26 || >=27'))
  assert.ok(within(supported, '^22 || ^24.15.0 || ^26.0.0 || >=27.0.0'))
  assert.ok(within(supported, '>=24.15.0 || ^22.0.0'))
  assert.ok(within(supported, '^22.22.2 || ^24.15.0 || >=26.0.0 || ^26.3.0'))
  assert.ok(within('>=26.0.0', '^26 || ^27 || >=28'))
  // A hole between the pieces still fails: 27.0.0 is allowed by the matrix but not by the dependency.
  assert.ok(!within(supported, '^22.22.2 || ^24.15.0 || ^26 || >=27.0.1'))
  assert.ok(!within(supported, '^22.22.2 || ^24.15.0 || ^26 || ^28'))
  assert.ok(!within(supported, '^22.22.2 || ^24 || ^26'))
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
