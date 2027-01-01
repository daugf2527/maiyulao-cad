import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { parseAst, transformWithOxc } from 'vite'

// Scripts sent to `maiyulao-cad mcp` call the `cad.*` namespace. Every name they read must
// still exist in docs/api_surface.json (stable or experimental `cad_export`).
// Parses every .ts/.tsx/.mjs/.js file under web/ (excluding node_modules, dist, and this file)
// using Vite's built-in OXC parser (`transformWithOxc` + `parseAst`) rather than a hand-rolled lexer.
// Known blind spots: `doc.*` instance methods, dynamic `cad[k]`, `Reflect.get(cad, ...)`,
// and aliased bindings (`const c = cad`).
const here = path.dirname(fileURLToPath(import.meta.url))
const selfFile = fileURLToPath(import.meta.url)
const surface = JSON.parse(readFileSync(path.join(here, '../../docs/api_surface.json'), 'utf8')) as {
  stable: { cad_export: string[] }
  experimental: { cad_export: string[] }
  removed: { kind: string; name: string; replacement?: string }[]
}
const known = new Set([...surface.stable.cad_export, ...surface.experimental.cad_export])
const gone = new Map(
  surface.removed.filter(({ kind }) => kind === 'cad_export').map(({ name, replacement }) => [name, replacement]),
)

const dynamic = '${…}'
const DYN_ID = '__CAD_DYNAMIC_MEMBER__'
const skippedDirs = new Set(['node_modules', 'dist'])
const identRe = /^[A-Za-z_$][\w$]*$/

type AstNode = {
  type: string
  start?: number
  [key: string]: unknown
}

function isAstNode(value: unknown): value is AstNode {
  return typeof value === 'object' && value !== null && typeof (value as { type?: unknown }).type === 'string'
}

function unwrap(node: AstNode): AstNode {
  let cur = node
  while (cur.type === 'ParenthesizedExpression' || cur.type === 'ChainExpression' || cur.type === 'TSAsExpression' || cur.type === 'TSNonNullExpression') {
    const next = cur.expression
    if (!isAstNode(next)) break
    cur = next
  }
  return cur
}

function isCadNamespace(node: AstNode): boolean {
  const expr = unwrap(node)
  if (expr.type === 'Identifier') return expr.name === 'cad'
  if (expr.type === 'MemberExpression' && !expr.computed && !expr.optional) {
    const obj = isAstNode(expr.object) ? unwrap(expr.object) : null
    const prop = isAstNode(expr.property) ? expr.property : null
    return Boolean(obj && obj.type === 'Identifier' && obj.name === 'globalThis' && prop && prop.type === 'Identifier' && prop.name === 'cad')
  }
  return false
}

function keyName(node: AstNode): string | null {
  if (node.type === 'Identifier' && typeof node.name === 'string') return node.name
  if (node.type === 'Literal' && typeof node.value === 'string' && identRe.test(node.value)) return node.value
  if (node.type === 'TemplateLiteral') {
    const quasis = node.quasis as AstNode[]
    const exprs = node.expressions as AstNode[]
    if (exprs.length === 0 && quasis.length === 1) {
      const raw = (quasis[0]!.value as { cooked?: string | null }).cooked
      if (typeof raw === 'string' && identRe.test(raw)) return raw
    }
  }
  return null
}

function literalText(node: AstNode): string | null {
  if (node.type === 'Literal' && typeof node.value === 'string') return node.value
  if (node.type === 'TemplateLiteral') {
    const quasis = node.quasis as AstNode[]
    const exprs = node.expressions as AstNode[]
    if (exprs.length === 0 && quasis.length === 1) {
      const raw = (quasis[0]!.value as { cooked?: string | null }).cooked
      if (typeof raw === 'string') return raw
    }
  }
  return null
}

function templateToCode(node: AstNode): string {
  const quasis = node.quasis as AstNode[]
  const exprs = node.expressions as AstNode[]
  let out = ''
  for (let i = 0; i < quasis.length; i++) {
    out += (quasis[i]!.value as { cooked?: string | null; raw: string }).cooked ?? (quasis[i]!.value as { raw: string }).raw
    if (i < exprs.length) {
      const inner = literalText(exprs[i]!)
      out += inner !== null && !out.trimEnd().endsWith('.') ? JSON.stringify(inner) : DYN_ID
    }
  }
  return out
}

function parseProgram(code: string, allowReturn: boolean): AstNode | null {
  try {
    return parseAst(code) as unknown as AstNode
  } catch {
    if (!allowReturn) return null
    try {
      return parseAst(`function _() {\n${code}\n}`) as unknown as AstNode
    } catch {
      return null
    }
  }
}

function collectEmbedded(text: string, hits: { pos: number; name: string }[], basePos: number) {
  if (!text.includes('cad')) return
  const ast = parseProgram(text, true)
  if (ast) {
    collectFromAst(ast, hits, true, basePos)
    return
  }
  // `cli.smoke.ts` embeds scripts inside backtick-delimited commands (e.g. `USE ask \`return cad.open(...)\``).
  for (const match of text.matchAll(/`([^`]+)`/g)) {
    const inner = match[1]
    if (inner && inner.includes('cad')) collectEmbedded(inner, hits, basePos + (match.index ?? 0))
  }
}

function isBareEmbeddedMember(ast: AstNode, node: AstNode): boolean {
  const body = (ast.type === 'Program' && Array.isArray(ast.body)) ? ast.body as AstNode[] : []
  const stmt = body.length === 1 && body[0]!.type === 'FunctionDeclaration'
    ? ((body[0]!.body as AstNode).body as AstNode[])
    : body
  if (stmt.length !== 1 || stmt[0]!.type !== 'ExpressionStatement') return false
  const expr = unwrap(stmt[0]!.expression as AstNode)
  if (expr === node) return true
  // Path/file strings such as `'testing/cad.mjs'` or `'maiyulao-cad.exe'` parse as `/` or `-` arithmetic.
  return expr.type === 'BinaryExpression' && (expr.operator === '/' || expr.operator === '-') && expr.right === node
}

function collectFromAst(root: AstNode, hits: { pos: number; name: string }[], embedded: boolean, basePos = 0) {
  const push = (node: AstNode, name: string) => hits.push({ pos: basePos + (node.start ?? 0), name })
  const visit = (node: AstNode) => {
    if (node.type === 'MemberExpression' && isAstNode(node.object) && isAstNode(node.property) && isCadNamespace(node.object)) {
      if (node.computed) {
        const arg = node.property
        const lit = literalText(arg)
        if (lit !== null) {
          if (lit.includes(DYN_ID)) push(node.object, dynamic)
          else if (identRe.test(lit)) push(node.object, lit)
        } else if (arg.type === 'Identifier' && arg.name === DYN_ID) {
          push(node.object, dynamic)
        } else if (arg.type === 'TemplateLiteral' && templateToCode(arg).includes(DYN_ID)) {
          push(node.object, dynamic)
        }
      } else {
        const name = keyName(node.property)
        if (name && (name === DYN_ID || !(embedded && isBareEmbeddedMember(root, node)))) {
          push(node.object, name === DYN_ID ? dynamic : name)
        }
      }
    } else if (
      (node.type === 'VariableDeclarator' && isAstNode(node.id) && node.id.type === 'ObjectPattern' && isAstNode(node.init) && isCadNamespace(node.init))
      || (node.type === 'AssignmentExpression' && node.operator === '=' && isAstNode(node.left) && node.left.type === 'ObjectPattern' && isAstNode(node.right) && isCadNamespace(node.right))
    ) {
      const pattern = (node.type === 'VariableDeclarator' ? node.id : node.left) as AstNode
      const target = (node.type === 'VariableDeclarator' ? node.init : node.right) as AstNode
      for (const prop of (pattern.properties as AstNode[])) {
        if (prop.type === 'Property' && isAstNode(prop.key) && !prop.computed) {
          const name = keyName(prop.key)
          if (name) push(target, name)
        }
      }
    } else if (!embedded && node.type === 'Literal' && typeof node.value === 'string') {
      collectEmbedded(node.value, hits, node.start ?? 0)
      return
    } else if (!embedded && node.type === 'TemplateLiteral') {
      collectEmbedded(templateToCode(node), hits, node.start ?? 0)
      for (const expr of (node.expressions as AstNode[])) visit(expr)
      return
    }
    for (const [k, v] of Object.entries(node)) {
      if (k === 'type' || k === 'start' || k === 'end' || k === 'loc') continue
      if (Array.isArray(v)) {
        for (const item of v) if (isAstNode(item)) visit(item)
      } else if (isAstNode(v)) {
        visit(v)
      }
    }
  }
  visit(root)
}

async function uses(source: string, fileName = 'script.ts'): Promise<string[]> {
  let code = source
  try {
    code = (await transformWithOxc(source, fileName)).code
  } catch {
    // Fragments such as `return cad.open("a.dwg")` need the function wrapper inside parseProgram.
  }
  const ast = parseProgram(code, true)
  if (!ast) return []
  const hits: { pos: number; name: string }[] = []
  collectFromAst(ast, hits, false)
  return hits.sort((a, b) => a.pos - b.pos).map(({ name }) => name)
}

const sources = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const file = path.join(dir, entry.name)
    if (entry.isDirectory()) return skippedDirs.has(entry.name) ? [] : sources(file)
    return /\.(?:tsx?|mjs|js)$/.test(entry.name) && file !== selfFile ? [file] : []
  })

test('finds the cad names a script uses, also a name that was taken away', async () => {
  assert.deepEqual(await uses('return cad.open("a.dwg"); cad.annotate ("x", "y", []); new cad.Sketch()'), ['open', 'annotate', 'Sketch'])
  const old = await uses(`return cad.${'note'}("a.dxf", "b.dxf", [])`)
  assert.deepEqual(old, ['note'])
  assert.ok(!known.has(old[0]!) && gone.has(old[0]!), 'note is a removed name')
})

test('a removed name is caught across supported call, member, and destructuring forms', async () => {
  const written = [
    'cad.note()',
    'cad?.note()',
    'return cad\n  .note("a", "b", [])',
    'cad . note("a")',
    'cad["note"]',
    'cad["note"]("a")',
    "cad?.[ 'note' ]('a')",
    'cad[`note`]',
    '`cad[${"note"}]`',
    "`cad[${'note'}]`",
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
  for (const script of written) assert.deepEqual(await uses(script), ['note'], script)
  assert.deepEqual(await uses('const { open, note: n, ...rest } = cad'), ['open', 'note'])
  assert.deepEqual(await uses('`const u = "http://x"; return cad.note()`'), ['note'])
})

test('comments, prose, paths, and unrelated bindings are ignored', async () => {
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
  for (const script of written) assert.deepEqual(await uses(script), [], script)
  assert.deepEqual(await uses('const { ok } = cad.open("a").summary()'), ['open'])
})

test('a member built while the script runs is reported, not read as a name', async () => {
  const written = ['`return cad.${n}("a")`', '`cad?.${n}`', '`cad["${n}"]("a")`', '`cad[\\`${n}\\`]`', '`cad.${"note"}`', '`cad[${n}]`']
  for (const script of written) assert.deepEqual(await uses(script), [dynamic], script)
  assert.deepEqual(await uses('cad.$("a"); cad["$y"]'), ['$', '$y'])
})

test('nothing under web/ uses a cad name the program no longer has', async () => {
  const problem = (name: string) =>
    name === dynamic
      ? ' builds the member name while the script runs, so it can not be checked against docs/api_surface.json: write the name out'
      : gone.has(name)
        ? ` was removed, use ${gone.get(name)}`
        : ' is not in docs/api_surface.json'
  const files = sources(path.join(here, '..'))
  assert.ok(files.length > 0)
  const allHits = await Promise.all(files.map(async (file) => (await uses(readFileSync(file, 'utf8'), file)).map((name) => ({ file, name }))))
  const hits = allHits.flat()
  assert.ok(hits.length > 0, 'expected real cad.* calls under web/')
  const wrong = hits
    .filter(({ name }) => !known.has(name))
    .map(({ file, name }) => `${path.relative(here, file)}: cad.${name}${problem(name)}`)
  assert.deepEqual(wrong, [])
})
