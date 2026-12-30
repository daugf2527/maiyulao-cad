import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'

// Scripts sent to `maiyulao-cad mcp` call the `cad.*` namespace. Every name they read must
// still exist in docs/api_surface.json (stable or experimental `cad_export`).
// Scans every .ts/.tsx/.mjs/.js file under web/ (excluding node_modules, dist, and this file).
// Known blind spots: `doc.*` instance methods, dynamic `cad[k]`, `Reflect.get(cad, ...)`,
// aliased bindings (`const c = cad`), and bare dot reads not immediately called or chained
// (e.g. `const f = cad.note; f()`).
const here = path.dirname(fileURLToPath(import.meta.url))
const selfFile = fileURLToPath(import.meta.url)
const surface = JSON.parse(readFileSync(path.join(here, '../../docs/api_surface.json'), 'utf8')) as {
  stable: { cad_export: string[] }
  experimental: { cad_export: string[] }
  removed: { kind: string; name: string; replacement?: string }[]
}
const known = new Set([...surface.stable.cad_export, ...surface.experimental.cad_export])
const gone = new Map(surface.removed.filter(({ kind }) => kind === 'cad_export').map(({ name, replacement }) => [name, replacement]))

const dynamic = '${…}'
const skippedDirs = new Set(['node_modules', 'dist'])
const identChar = /[\w$]/
const regexPrefixKeywords = new Set(['return', 'throw', 'case', 'typeof', 'void', 'delete', 'in', 'instanceof', 'of', 'await', 'yield', 'new', 'else', 'do'])
const regexPrefixPunct = new Set(['=', '(', '[', '{', ',', ';', ':', '!', '&', '|', '?', '+', '-', '*', '%', '^', '~'])
const wsOrBlockComment = '(?:\\s|\\/\\*[\\s\\S]*?\\*\\/)*'
const ident = '[A-Za-z_$][\\w$]*'

// Small deterministic lexer that strips `//` and `/* ... */` comments outside strings,
// preserves string/template text verbatim (so `http://` inside strings stays intact),
// strips comments inside `${...}` template expressions, and blanks regex literals so
// patterns like `/cad\.open\(/` are not mistaken for calls.
function findRegexEnd(source: string, start: number): number {
  let inClass = false
  for (let i = start + 1; i < source.length; i++) {
    const ch = source[i]!
    if (ch === '\\') {
      if (i + 1 < source.length && source[i + 1] !== '\n' && source[i + 1] !== '\r') i++
      continue
    }
    if (ch === '\n' || ch === '\r') return -1
    if (ch === '[') inClass = true
    else if (ch === ']') inClass = false
    else if (ch === '/' && !inClass) return i
  }
  return -1
}

function stripComments(source: string): string {
  const out: string[] = []
  const templateStack: number[] = []
  let inTemplateText = false
  let prevSig: 'op' | 'value' = 'op'
  let afterDot = false
  let i = 0

  while (i < source.length) {
    const ch = source[i]!
    const next = source[i + 1]

    if (inTemplateText) {
      if (ch === '\\' && i + 1 < source.length) {
        out.push(ch, next!)
        i += 2
        continue
      }
      if (ch === '`') {
        out.push(ch)
        inTemplateText = false
        prevSig = 'value'
        afterDot = false
        i++
        continue
      }
      if (ch === '$' && next === '{') {
        out.push('${')
        templateStack.push(1)
        inTemplateText = false
        prevSig = 'op'
        afterDot = false
        i += 2
        continue
      }
      out.push(ch)
      i++
      continue
    }

    if (ch === '/' && next === '/') {
      out.push(' ')
      i += 2
      while (i < source.length && source[i] !== '\n') i++
      continue
    }
    if (ch === '/' && next === '*') {
      out.push(' ')
      i += 2
      while (i < source.length && !(source[i] === '*' && source[i + 1] === '/')) {
        if (source[i] === '\n') out.push('\n')
        i++
      }
      i += 2
      continue
    }
    if (ch === '"' || ch === "'") {
      const quote = ch
      out.push(ch)
      i++
      while (i < source.length) {
        const cur = source[i]!
        out.push(cur)
        i++
        if (cur === '\\' && i < source.length) {
          out.push(source[i]!)
          i++
          continue
        }
        if (cur === quote) break
      }
      prevSig = 'value'
      afterDot = false
      continue
    }
    if (ch === '`') {
      out.push(ch)
      inTemplateText = true
      i++
      continue
    }
    if (ch === '/' && prevSig === 'op' && source[i - 1] !== '<') {
      const end = findRegexEnd(source, i)
      if (end !== -1) {
        out.push(' '.repeat(end - i + 1))
        i = end + 1
        while (i < source.length && /[A-Za-z]/.test(source[i]!)) {
          out.push(' ')
          i++
        }
        prevSig = 'value'
        afterDot = false
        continue
      }
    }
    if (ch === '{') {
      if (templateStack.length > 0) templateStack[templateStack.length - 1]!++
      out.push(ch)
      prevSig = 'op'
      afterDot = false
      i++
      continue
    }
    if (ch === '}') {
      if (templateStack.length > 0) {
        templateStack[templateStack.length - 1]!--
        if (templateStack[templateStack.length - 1] === 0) {
          templateStack.pop()
          out.push(ch)
          inTemplateText = true
          i++
          continue
        }
      }
      out.push(ch)
      prevSig = 'value'
      afterDot = false
      i++
      continue
    }
    if (/\s/.test(ch)) {
      out.push(ch)
      i++
      continue
    }
    if ((ch === '+' && next === '+') || (ch === '-' && next === '-')) {
      out.push(ch, next)
      prevSig = 'value'
      afterDot = false
      i += 2
      continue
    }
    if (/[A-Za-z_$]/.test(ch)) {
      let end = i + 1
      while (end < source.length && identChar.test(source[end]!)) end++
      const word = source.slice(i, end)
      out.push(word)
      prevSig = !afterDot && regexPrefixKeywords.has(word) ? 'op' : 'value'
      afterDot = false
      i = end
      continue
    }
    if (/\d/.test(ch)) {
      out.push(ch)
      prevSig = 'value'
      afterDot = false
      i++
      continue
    }
    out.push(ch)
    afterDot = ch === '.'
    prevSig = regexPrefixPunct.has(ch) ? 'op' : 'value'
    i++
  }
  return out.join('')
}

function skipWsBack(source: string, idx: number): number {
  let i = idx
  while (i >= 0 && /\s/.test(source[i]!)) i--
  return i
}

function skipWsForward(source: string, idx: number): number {
  let i = idx
  while (i < source.length) {
    if (/\s/.test(source[i]!)) {
      i++
      continue
    }
    if (source[i] === '/' && source[i + 1] === '*') {
      const end = source.indexOf('*/', i + 2)
      if (end === -1) return source.length
      i = end + 2
      continue
    }
    break
  }
  return i
}

function isStandaloneWordEndingAt(source: string, endIdx: number, word: string): boolean {
  const start = endIdx - word.length + 1
  if (start < 0 || source.slice(start, endIdx + 1) !== word) return false
  if (start > 0 && /[\w$#.]/.test(source[start - 1]!)) return false
  return true
}

function isCallGroupingOpen(source: string, openIdx: number): boolean {
  const prev = skipWsBack(source, openIdx - 1)
  if (prev < 0) return true
  const ch = source[prev]!
  if (ch === ')' || ch === ']') return false
  if (!identChar.test(ch)) return true
  let start = prev
  while (start > 0 && identChar.test(source[start - 1]!)) start--
  return regexPrefixKeywords.has(source.slice(start, prev + 1))
}

function isCadNamespace(source: string, cadStart: number): boolean {
  // Identifier continuation or private field / backslash directly touching `cad` is not the binding.
  if (cadStart > 0 && /[\w$#\\]/.test(source[cadStart - 1]!)) return false
  // Reject `// cad.note()` and `http://cad.note()` inside strings without affecting `1/cad.note()`.
  let lineBack = cadStart - 1
  while (lineBack >= 0 && (source[lineBack] === ' ' || source[lineBack] === '\t')) lineBack--
  if (lineBack >= 1 && source[lineBack] === '/' && source[lineBack - 1] === '/') return false
  const prev = skipWsBack(source, cadStart - 1)
  if (prev < 0) return true
  if (source[prev] === '.') {
    // Allow spread `...cad`.
    if (prev >= 2 && source[prev - 1] === '.' && source[prev - 2] === '.') return true
    const dotStart = prev >= 1 && source[prev - 1] === '?' ? prev - 1 : prev
    const beforeDot = skipWsBack(source, dotStart - 1)
    return beforeDot >= 0 && isStandaloneWordEndingAt(source, beforeDot, 'globalThis')
  }
  return true
}

function hasMemberFollowUp(source: string, idx: number): boolean {
  const pos = skipWsForward(source, idx)
  if (pos >= source.length) return false
  const ch = source[pos]!
  if (ch === '(' || ch === '[') return true
  if (ch === '?' && source[pos + 1] === '.') {
    const afterOpt = skipWsForward(source, pos + 2)
    return source[afterOpt] === '(' || source[afterOpt] === '[' || /[A-Za-z_$]/.test(source[afterOpt] ?? '')
  }
  if (ch === '.') {
    const afterDot = skipWsForward(source, pos + 1)
    return /[A-Za-z_$]/.test(source[afterDot] ?? '')
  }
  return false
}

function findMatchingOpenBrace(source: string, closeIdx: number): number {
  let depth = 0
  for (let i = closeIdx; i >= 0; i--) {
    const ch = source[i]!
    if (ch === '}') depth++
    else if (ch === '{') {
      depth--
      if (depth === 0) return i
    }
  }
  return -1
}

function parseDestructuredKeys(body: string): string[] {
  const keys: string[] = []
  let depthParen = 0
  let depthBracket = 0
  let depthBrace = 0
  let quote: string | null = null
  let itemStart = 0

  const flush = (end: number) => {
    const part = body.slice(itemStart, end).trim()
    if (!part || part.startsWith('...')) return
    const keyMatch = /^(?:(?<q>['"])(?<qkey>[A-Za-z_$][\w$]*)\k<q>|(?<key>[A-Za-z_$][\w$]*))(?:\s*(?:[:=,]|$))/.exec(part)
    const key = keyMatch?.groups?.qkey ?? keyMatch?.groups?.key
    if (key) keys.push(key)
  }

  for (let i = 0; i < body.length; i++) {
    const ch = body[i]!
    if (quote) {
      if (ch === '\\') i++
      else if (ch === quote) quote = null
      continue
    }
    if (ch === '"' || ch === "'" || ch === '`') quote = ch
    else if (ch === '(') depthParen++
    else if (ch === ')') depthParen--
    else if (ch === '[') depthBracket++
    else if (ch === ']') depthBracket--
    else if (ch === '{') depthBrace++
    else if (ch === '}') depthBrace--
    else if (ch === ',' && depthParen === 0 && depthBracket === 0 && depthBrace === 0) {
      flush(i)
      itemStart = i + 1
    }
  }
  flush(body.length)
  return keys
}

const bindingPrefix = `(?<pre>(?<prefix>\\(?)${wsOrBlockComment}(?:globalThis${wsOrBlockComment}(?:\\?\\.|\\.)${wsOrBlockComment})?)cad(?<closeParen>\\)?)`
const dotMember = new RegExp(`${bindingPrefix}${wsOrBlockComment}(?:\\?\\.|\\.)${wsOrBlockComment}(?:(?<dotDynamic>\\$\\{)|(?<dot>${ident})(?![\\w$]))`, 'g')
const bracketMember = new RegExp(
  `${bindingPrefix}${wsOrBlockComment}(?:\\?\\.)?${wsOrBlockComment}\\[${wsOrBlockComment}(?:\\$\\{${wsOrBlockComment}(?:(?<iq>['"\`])(?<ikey>${ident})\\k<iq>|(?<iDynamic>[^}]+))${wsOrBlockComment}\\}|(?<q>['"\`])(?:(?<keyDynamic>\\$\\{[^}]*\\})|(?<key>${ident}))\\k<q>)${wsOrBlockComment}\\]`,
  'g',
)
const destructureAssign = /(?<![=!<>+\-*/%&|^])=(?![=>])/g
const rhsCad = new RegExp(`^(?<pre>${wsOrBlockComment}(?<open>\\(?)${wsOrBlockComment}(?:globalThis${wsOrBlockComment}(?:\\?\\.|\\.)${wsOrBlockComment})?)cad(?<close>\\)?)(?![\\w$])`)

function checkWrappedBinding(source: string, matchStart: number, cadPos: number, isWrapped: boolean): number | null {
  if (isWrapped && !isCallGroupingOpen(source, matchStart)) return null
  if (!isCadNamespace(source, cadPos)) return null
  return cadPos
}

const uses = (source: string): string[] => {
  const cleaned = stripComments(source)
  const hits: { index: number; name: string }[] = []
  const seen = new Set<number>()

  for (const match of cleaned.matchAll(dotMember)) {
    const groups = match.groups!
    const hasOpen = groups.prefix === '('
    const hasClose = groups.closeParen === ')'
    if (hasOpen !== hasClose && hasClose) continue
    const cadPos = checkWrappedBinding(cleaned, match.index, match.index + groups.pre!.length, hasOpen && hasClose)
    if (cadPos === null || seen.has(cadPos)) continue
    if (groups.dotDynamic) {
      seen.add(cadPos)
      hits.push({ index: cadPos, name: dynamic })
      continue
    }
    if (!hasMemberFollowUp(cleaned, match.index + match[0].length)) continue
    seen.add(cadPos)
    hits.push({ index: cadPos, name: groups.dot! })
  }

  for (const match of cleaned.matchAll(bracketMember)) {
    const groups = match.groups!
    const hasOpen = groups.prefix === '('
    const hasClose = groups.closeParen === ')'
    if (hasOpen !== hasClose && hasClose) continue
    const cadPos = checkWrappedBinding(cleaned, match.index, match.index + groups.pre!.length, hasOpen && hasClose)
    if (cadPos === null || seen.has(cadPos)) continue
    seen.add(cadPos)
    if (groups.keyDynamic || groups.iDynamic) hits.push({ index: cadPos, name: dynamic })
    else hits.push({ index: cadPos, name: (groups.key ?? groups.ikey)! })
  }

  for (const eq of cleaned.matchAll(destructureAssign)) {
    const rhsStart = eq.index + 1
    const rhs = rhsCad.exec(cleaned.slice(rhsStart))
    if (!rhs) continue
    const hasOpen = rhs.groups!.open === '('
    const hasClose = rhs.groups!.close === ')'
    if (hasOpen !== hasClose) continue
    const cadPos = rhsStart + rhs.groups!.pre!.length
    if (!isCadNamespace(cleaned, cadPos)) continue
    const afterRhs = skipWsForward(cleaned, rhsStart + rhs[0].length)
    // `const { ok } = cad.open("a")` destructures the return value, not the `cad` namespace.
    const nextChar = cleaned[afterRhs]
    if (nextChar === '.' || nextChar === '[' || (nextChar === '?' && cleaned[afterRhs + 1] === '.')) continue
    if (hasOpen && !isCallGroupingOpen(cleaned, rhsStart + rhs[0].indexOf('('))) continue
    const closeBrace = skipWsBack(cleaned, eq.index - 1)
    if (closeBrace < 0 || cleaned[closeBrace] !== '}') continue
    const openBrace = findMatchingOpenBrace(cleaned, closeBrace)
    if (openBrace === -1) continue
    for (const key of parseDestructuredKeys(cleaned.slice(openBrace + 1, closeBrace))) {
      hits.push({ index: cadPos, name: key })
    }
  }

  return hits.sort((a, b) => a.index - b.index).map(({ name }) => name)
}

const sources = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const file = path.join(dir, entry.name)
    if (entry.isDirectory()) return skippedDirs.has(entry.name) ? [] : sources(file)
    return /\.(?:tsx?|mjs|js)$/.test(entry.name) && file !== selfFile ? [file] : []
  })

test('finds the cad names a script uses, also a name that was taken away', () => {
  assert.deepEqual(uses('return cad.open("a.dwg"); cad.annotate ("x", "y", []); new cad.Sketch()'), ['open', 'annotate', 'Sketch'])
  const old = uses(`return cad.${'note'}("a.dxf", "b.dxf", [])`)
  assert.deepEqual(old, ['note'])
  assert.ok(!known.has(old[0]!) && gone.has(old[0]!), 'note is a removed name')
})

test('a removed name is caught across supported call, member, and destructuring forms', () => {
  const written = [
    'cad.note()',
    'cad?.note()',
    'return cad\n  .note("a", "b", [])',
    'cad . note("a")',
    'cad["note"]',
    'cad["note"]("a")',
    "cad?.[ 'note' ]('a')",
    'cad[`note`]',
    'cad[${"note"}]',
    "cad[${'note'}]",
    'const { note } = cad',
    'const { note: n } = cad',
    'const { note: n = fallback } = cad',
    'const { note } = globalThis.cad',
    '(cad).note()',
    '(globalThis.cad).note()',
    'globalThis.cad.note()',
    '1/cad.note()',
    'a-cad.note()',
    'cad/*c*/.note()',
    'cad.note?.("a")',
    'cad.note.call(null, "a")',
    'f(...cad.note("a"))',
    `'cad.note("a")'`,
  ]
  for (const script of written) assert.deepEqual(uses(script), ['note'], script)
  assert.deepEqual(uses('const { open, note: n, ...rest } = cad'), ['open', 'note'])
  assert.deepEqual(uses('`const u = "http://x"; return cad.note()`'), ['note'])
})

test('comments, prose, paths, and unrelated bindings are ignored', () => {
  const written = [
    '// cad.note()',
    '/* cad.note() */',
    '/*\n * cad.note()\n */',
    '"use cad.note instead of cad.annotate"',
    "'use cad.note instead of cad.annotate'",
    '`use cad.note instead of cad.annotate`',
    'my_cad.note()',
    'http://cad.note()',
    '"http://cad.note()"',
    'other.cad.note()',
    'other?.cad.note()',
    'this.#cad.note()',
    'other.globalThis.cad.note()',
    'foo(globalThis.cad).note()',
    'foo(cad).note()',
    '$cad.note()',
    '_cad.note()',
    'mycad.note()',
    'cadence.note()',
    'cad[note]("a")',
    'cad["note-x"]',
    'cad.5',
    "'testing/cad.mjs'",
    "path.join(temp, 'cad.mjs')",
    '"maiyulao-cad.exe"',
    'C:\\bin\\cad.exe',
    "'cad.mjs'",
    '"cad.note"',
    'const re = /cad\\.open\\("([^"]+)"/.exec(code)',
    'const re = /cad.note()/.test(code)',
    'import x from "./cad.mjs"; cadence.open(); const cad2 = 1; cad',
  ]
  for (const script of written) assert.deepEqual(uses(script), [], script)
  assert.deepEqual(uses('const { ok } = cad.open("a").summary()'), ['open'])
})

test('a member built while the script runs is reported, not read as a name', () => {
  const written = ['`return cad.${n}("a")`', '`cad?.${n}`', '`cad["${n}"]("a")`', '`cad[`${n}`]`', '`cad.${"note"}`', '`cad[${n}]`']
  for (const script of written) assert.deepEqual(uses(script), [dynamic], script)
  assert.deepEqual(uses('cad.$("a"); cad["$y"]'), ['$', '$y'])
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
  const hits = files.flatMap((file) => uses(readFileSync(file, 'utf8')).map((name) => ({ file, name })))
  assert.ok(hits.length > 0, 'expected real cad.* calls under web/')
  const wrong = hits
    .filter(({ name }) => !known.has(name))
    .map(({ file, name }) => `${path.relative(here, file)}: cad.${name}${problem(name)}`)
  assert.deepEqual(wrong, [])
})
