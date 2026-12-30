import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'

// The scripts the page runs through the real program use `cad.*`. They must use the
// names the program has today (docs/api_surface.json), not names it has taken away.
const here = path.dirname(fileURLToPath(import.meta.url))
const surface = JSON.parse(readFileSync(path.join(here, '../../docs/api_surface.json'), 'utf8')) as {
  stable: { cad_export: string[] }
  experimental: { cad_export: string[] }
  removed: { kind: string; name: string; replacement?: string }[]
}
const known = new Set([...surface.stable.cad_export, ...surface.experimental.cad_export])
const gone = new Map(surface.removed.filter(({ kind }) => kind === 'cad_export').map(({ name, replacement }) => [name, replacement]))

// Every read of a member of the `cad` namespace, however it is then used (called, with `new`,
// through `.call`, `?.()` or stored first): `cad.x`, `cad?.x`, `cad["x"]`, `cad?.["x"]`, with any
// spaces or line breaks around the dot. `cad` has to be the binding itself: not part of a longer
// name (`cadence`, `$cad`) and not a property of something else (`other.cad`, `this.#cad`), while
// a spread `...cad` still is the binding. A file name is not a read either: `cad` inside a path
// (`testing/cad.mjs`, `maiyulao-cad.exe`) or a dotted name that closes its quote right away
// (`'cad.mjs'`), which a script never does since a member is not followed by a string.
const member =
  /(?<![\w$#/\\-])(?<!(?:^|[^.])\.)cad\s*(?:(?:\?\.|\.)\s*([A-Za-z_$][\w$]*)(?![\w$'"])|(?:\?\.)?\s*\[\s*(['"])([A-Za-z_$][\w$]*)\2\s*\])/g
const uses = (source: string) => [...source.matchAll(member)].map((match) => (match[1] ?? match[3])!)

const sources = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const file = path.join(dir, entry.name)
    if (entry.isDirectory()) return entry.name === 'node_modules' ? [] : sources(file)
    return /\.tsx?$/.test(entry.name) && file !== fileURLToPath(import.meta.url) ? [file] : []
  })

test('finds the cad names a script uses, also a name that was taken away', () => {
  assert.deepEqual(uses('return cad.open("a.dwg"); cad.annotate ("x", "y", []); new cad.Sketch()'), ['open', 'annotate', 'Sketch'])
  const old = uses(`return cad.${'note'}("a.dxf", "b.dxf", [])`)
  assert.deepEqual(old, ['note'])
  assert.ok(!known.has(old[0]!) && gone.has(old[0]!), 'note is a removed name')
  assert.deepEqual(uses('import x from "./cad.mjs"; cadence.open(); const cad2 = 1; cad'), [])
})

test('a removed name is found however the script reaches it', () => {
  const name = 'note'
  const written = [
    `cad?.${name}("a")`,
    `return cad\n  .${name}("a", "b", [])`,
    `cad . ${name}("a")`,
    `cad .\n${name}`,
    `cad["${name}"]("a")`,
    `cad?.[ '${name}' ]("a")`,
    `cad.${name}?.("a")`,
    `cad.${name}.call(null, "a")`,
    `const f = cad.${name}; f("a")`,
    `f(...cad.${name}("a"))`,
    '`return cad.' + name + '`',
  ]
  for (const script of written) assert.deepEqual(uses(script), [name], script)
})

test('a cad that is not the namespace is left alone', () => {
  const name = 'note'
  const written = [
    `other.cad.${name}("a")`,
    `other?.cad.${name}("a")`,
    `this.#cad.${name}("a")`,
    `$cad.${name}("a")`,
    `_cad.${name}("a")`,
    `mycad.${name}("a")`,
    `cadence.${name}("a")`,
    `cad[${name}]("a")`,
    `cad["${name}-x"]`,
    `cad.5`,
    `'testing/cad.mjs'`,
    `path.join(temp, 'cad.mjs')`,
    `"maiyulao-cad.exe"`,
    'C:\\bin\\cad.exe',
  ]
  for (const script of written) assert.deepEqual(uses(script), [], script)
})

test('the server only uses cad names the program still has', () => {
  const files = sources(path.join(here, '..'))
  assert.ok(files.length > 0)
  const wrong = files.flatMap((file) =>
    uses(readFileSync(file, 'utf8'))
      .filter((name) => !known.has(name))
      .map((name) => `${path.relative(here, file)}: cad.${name}${gone.has(name) ? ` was removed, use ${gone.get(name)}` : ' is not in docs/api_surface.json'}`),
  )
  assert.deepEqual(wrong, [])
})
