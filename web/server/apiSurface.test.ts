import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'

// The scripts the page runs through the real program call `cad.*`. They must use the
// names the program has today (docs/api_surface.json), not names it has taken away.
const here = path.dirname(fileURLToPath(import.meta.url))
const surface = JSON.parse(readFileSync(path.join(here, '../../docs/api_surface.json'), 'utf8')) as {
  stable: { cad_export: string[] }
  experimental: { cad_export: string[] }
  removed: { kind: string; name: string; replacement?: string }[]
}
const known = new Set([...surface.stable.cad_export, ...surface.experimental.cad_export])
const gone = new Map(surface.removed.filter(({ kind }) => kind === 'cad_export').map(({ name, replacement }) => [name, replacement]))

const calls = (source: string) => [...source.matchAll(/\bcad\.([A-Za-z_$][\w$]*)\s*\(/g)].map((match) => match[1]!)

const sources = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const file = path.join(dir, entry.name)
    if (entry.isDirectory()) return entry.name === 'node_modules' ? [] : sources(file)
    return /\.tsx?$/.test(entry.name) && file !== fileURLToPath(import.meta.url) ? [file] : []
  })

test('finds the calls of a script, also a name that was taken away', () => {
  assert.deepEqual(calls('return cad.open("a.dwg"); cad . open; cad.annotate ("x", "y", [])'), ['open', 'annotate'])
  const old = calls(`return cad.${'note'}("a.dxf", "b.dxf", [])`)
  assert.deepEqual(old, ['note'])
  assert.ok(!known.has(old[0]!) && gone.has(old[0]!), 'note is a removed name')
  assert.deepEqual(calls('import x from "./cad.mjs"; cadence.open()'), [])
})

test('the server only calls cad names the program still has', () => {
  const files = sources(path.join(here, '..'))
  assert.ok(files.length > 0)
  const wrong = files.flatMap((file) =>
    calls(readFileSync(file, 'utf8'))
      .filter((name) => !known.has(name))
      .map((name) => `${path.relative(here, file)}: cad.${name}${gone.has(name) ? ` was removed, use ${gone.get(name)}` : ' is not in docs/api_surface.json'}`),
  )
  assert.deepEqual(wrong, [])
})

