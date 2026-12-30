import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'

// The scripts the page runs through the real program use `cad.*`. They must use the
// names the program has today (docs/api_surface.json), not names it has taken away.
// Every .ts/.tsx file under web/ is checked (server, src, shared and tests alike; not
// node_modules), since a script can be written anywhere the page or its tests build one.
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
// a spread `...cad` still is the binding. `cad` inside a path is a file name, not a read
// (`testing/cad.mjs`, `maiyulao-cad.exe`).
// A member written as `${...}` inside a template (`cad.${n}`, `cad["${n}"]`) is built while the
// script runs, so no name can be checked: it comes back as `dynamic` and the check below fails on it.
const dynamic = '${…}'
const member =
  /(?<![\w$#/\\-])(?<!(?:^|[^.])\.)cad\s*(?:(?:\?\.|\.)\s*(?:(?<dotDynamic>\$\{)|(?<dot>[A-Za-z_$][\w$]*)(?![\w$]))|(?:\?\.)?\s*\[\s*(?<q>['"`])(?:(?<keyDynamic>\$\{[^}]*\})|(?<key>[A-Za-z_$][\w$]*))\k<q>\s*\])/g
const quotes = new Set([`'`, `"`])
const uses = (source: string) =>
  [...source.matchAll(member)].flatMap((match) => {
    const { dot, key, dotDynamic, keyDynamic } = match.groups!
    if (dotDynamic ?? keyDynamic) return [dynamic]
    // A string that holds nothing but `cad.x` (`'cad.mjs'`) is a file name: a script never closes
    // its quote right after a member. A script with more around it (`'return cad.note'`) is read.
    const before = source[match.index - 1]
    const after = source[match.index + match[0].length]
    if (dot !== undefined && before !== undefined && quotes.has(before) && after === before) return []
    return [(dot ?? key)!]
  })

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
    `'return cad.${name}'`,
    `"return cad.${name}"`,
    `'cad.${name}("a")'`,
    `cad[\`${name}\`]("a")`,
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
    `'cad.mjs'`,
    `"cad.mjs"`,
    // The one script this can not tell from a file name: a string that is only the member read.
    `"cad.${name}"`,
  ]
  for (const script of written) assert.deepEqual(uses(script), [], script)
})

test('a member built while the script runs is reported, not read as a name', () => {
  const written = ['`return cad.${n}("a")`', '`cad?.${n}`', '`cad["${n}"]("a")`', '`cad[`${n}`]`', '`cad.${"note"}`']
  for (const script of written) assert.deepEqual(uses(script), [dynamic], script)
  // `$` alone, or a name that starts with it, is a plain name and is still checked as one.
  assert.deepEqual(uses('cad.$("a"); cad.$x; cad["$y"]'), ['$', '$x', '$y'])
})

test('nothing under web/ uses a cad name the program no longer has', () => {
  const problem = (name: string) =>
    name === dynamic
      ? ' builds the member name while the script runs, so it can not be checked against docs/api_surface.json: write the name out'
      : gone.has(name)
        ? ` was removed, use ${gone.get(name)}`
        : ' is not in docs/api_surface.json'
  const files = sources(path.join(here, '..'))
  assert.ok(files.length > 0)
  const wrong = files.flatMap((file) =>
    uses(readFileSync(file, 'utf8'))
      .filter((name) => !known.has(name))
      .map((name) => `${path.relative(here, file)}: cad.${name}${problem(name)}`),
  )
  assert.deepEqual(wrong, [])
})
