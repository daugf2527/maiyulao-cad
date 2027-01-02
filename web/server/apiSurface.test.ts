import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { parseSync } from 'vite'

// Scripts sent to `maiyulao-cad mcp` call the `cad.*` namespace. Every name they read must
// still exist in docs/api_surface.json (stable or experimental `cad_export`).
// Parses every .ts/.tsx/.mjs/.js file under web/ (excluding node_modules, dist, and this file)
// using Vite's built-in OXC parser (`parseSync`) directly on raw TS/TSX/JS source so JSXText
// stays distinct from JS strings and parse errors fail loudly instead of returning `[]`.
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
  while (
    cur.type === 'ParenthesizedExpression'
    || cur.type === 'ChainExpression'
    || cur.type === 'TSAsExpression'
    || cur.type === 'TSTypeAssertion'
    || cur.type === 'TSNonNullExpression'
    || cur.type === 'TSSatisfiesExpression'
  ) {
    const next = cur.expression
    if (!isAstNode(next)) break
    cur = next
  }
  return cur
}

function staticString(node: AstNode): string | null {
  const expr = unwrap(node)
  if (expr.type === 'Literal' && typeof expr.value === 'string') return expr.value
  if (expr.type === 'TemplateLiteral') {
    const quasis = expr.quasis as AstNode[]
    const exprs = expr.expressions as AstNode[]
    if (exprs.length === 0 && quasis.length === 1) {
      const raw = (quasis[0]!.value as { cooked?: string | null }).cooked
      if (typeof raw === 'string') return raw
    }
    return null
  }
  if (expr.type === 'BinaryExpression' && expr.operator === '+' && isAstNode(expr.left) && isAstNode(expr.right)) {
    const left = staticString(expr.left)
    const right = staticString(expr.right)
    if (left !== null && right !== null) return left + right
  }
  return null
}

function keyName(node: AstNode, computed = false): string | null {
  const expr = unwrap(node)
  if (!computed && expr.type === 'Identifier' && typeof expr.name === 'string') return expr.name
  const str = staticString(expr)
  return str !== null && identRe.test(str) ? str : null
}

function isCadNamespace(node: AstNode, shadowed: ReadonlySet<string>): boolean {
  const expr = unwrap(node)
  if (expr.type === 'Identifier') return expr.name === 'cad' && !shadowed.has('cad')
  if (expr.type === 'MemberExpression' && isAstNode(expr.object) && isAstNode(expr.property)) {
    const obj = unwrap(expr.object)
    if (obj.type !== 'Identifier' || obj.name !== 'globalThis' || shadowed.has('globalThis')) return false
    return keyName(expr.property, Boolean(expr.computed)) === 'cad'
  }
  return false
}

function isJsxCadNamespace(node: AstNode, shadowed: ReadonlySet<string>): boolean {
  if (node.type === 'JSXIdentifier') return node.name === 'cad' && !shadowed.has('cad')
  if (node.type === 'JSXMemberExpression' && isAstNode(node.object) && isAstNode(node.property)) {
    return (
      node.object.type === 'JSXIdentifier'
      && node.object.name === 'globalThis'
      && !shadowed.has('globalThis')
      && node.property.type === 'JSXIdentifier'
      && node.property.name === 'cad'
    )
  }
  return false
}

function collectPatternNames(node: AstNode, out: Set<string>) {
  if (node.type === 'Identifier' && typeof node.name === 'string') {
    out.add(node.name)
  } else if (node.type === 'AssignmentPattern' && isAstNode(node.left)) {
    collectPatternNames(node.left, out)
  } else if (node.type === 'RestElement' && isAstNode(node.argument)) {
    collectPatternNames(node.argument, out)
  } else if (node.type === 'TSParameterProperty' && isAstNode(node.parameter)) {
    collectPatternNames(node.parameter, out)
  } else if (node.type === 'ArrayPattern' && Array.isArray(node.elements)) {
    for (const el of node.elements) if (isAstNode(el)) collectPatternNames(el, out)
  } else if (node.type === 'ObjectPattern' && Array.isArray(node.properties)) {
    for (const prop of node.properties) {
      if (!isAstNode(prop)) continue
      if (prop.type === 'Property' && isAstNode(prop.value)) collectPatternNames(prop.value, out)
      else if (prop.type === 'RestElement' && isAstNode(prop.argument)) collectPatternNames(prop.argument, out)
    }
  }
}

// Only runtime value bindings shadow `cad`/`globalThis`. Ambient `declare` forms and type-only imports
// describe the injected global rather than replace it, so they must not hide its uses.
function collectDeclBindings(stmt: AstNode, out: Set<string>) {
  if (stmt.declare === true) return
  if (stmt.type === 'ExportNamedDeclaration' && isAstNode(stmt.declaration)) {
    collectDeclBindings(stmt.declaration, out)
  } else if (stmt.type === 'ExportDefaultDeclaration' && isAstNode(stmt.declaration)) {
    if (stmt.declaration.type === 'FunctionDeclaration' || stmt.declaration.type === 'ClassDeclaration') {
      collectDeclBindings(stmt.declaration, out)
    }
  } else if (stmt.type === 'VariableDeclaration' && Array.isArray(stmt.declarations)) {
    for (const decl of stmt.declarations) {
      if (isAstNode(decl) && isAstNode(decl.id)) collectPatternNames(decl.id, out)
    }
  } else if (
    (stmt.type === 'FunctionDeclaration' || stmt.type === 'ClassDeclaration' || stmt.type === 'TSEnumDeclaration')
    && isAstNode(stmt.id)
  ) {
    collectPatternNames(stmt.id, out)
  } else if (stmt.type === 'ImportDeclaration' && stmt.importKind !== 'type' && Array.isArray(stmt.specifiers)) {
    for (const spec of stmt.specifiers) {
      if (isAstNode(spec) && spec.importKind !== 'type' && isAstNode(spec.local)) collectPatternNames(spec.local, out)
    }
  }
}

function collectBlockBindings(stmts: AstNode[], out: Set<string>) {
  for (const stmt of stmts) collectDeclBindings(stmt, out)
}

// `var` is function-scoped: collect every non-ambient `var` under a function body, program, namespace, or
// static block, stopping at nested functions, classes (whose static blocks own their `var`s), and namespaces /
// `declare global` blocks (their `var`s stay inside, and ambient ones must not hide the injected global).
function collectHoistedVars(node: AstNode, out: Set<string>) {
  if (
    node.type === 'FunctionDeclaration'
    || node.type === 'FunctionExpression'
    || node.type === 'ArrowFunctionExpression'
    || node.type === 'ClassDeclaration'
    || node.type === 'ClassExpression'
    || node.type === 'TSModuleDeclaration'
  ) {
    return
  }
  if (node.type === 'VariableDeclaration' && node.kind === 'var' && node.declare !== true && Array.isArray(node.declarations)) {
    for (const decl of node.declarations) {
      if (isAstNode(decl) && isAstNode(decl.id)) collectPatternNames(decl.id, out)
    }
    return
  }
  for (const [k, v] of Object.entries(node)) {
    if (k === 'type' || k === 'start' || k === 'end' || k === 'loc' || k === 'typeAnnotation' || k === 'returnType' || k === 'typeParameters' || k === 'typeArguments') continue
    if (Array.isArray(v)) {
      for (const item of v) if (isAstNode(item)) collectHoistedVars(item, out)
    } else if (isAstNode(v)) {
      collectHoistedVars(v, out)
    }
  }
}

function templateToCode(node: AstNode): string {
  const quasis = node.quasis as AstNode[]
  const exprs = node.expressions as AstNode[]
  let out = ''
  for (let i = 0; i < quasis.length; i++) {
    out += (quasis[i]!.value as { cooked?: string | null; raw: string }).cooked ?? (quasis[i]!.value as { raw: string }).raw
    if (i < exprs.length) {
      const inner = staticString(exprs[i]!)
      out += inner !== null && !out.trimEnd().endsWith('.') ? JSON.stringify(inner) : DYN_ID
    }
  }
  return out
}

function parseProgram(fileName: string, code: string, allowReturn: boolean, strict: boolean): AstNode | null {
  const first = parseSync(fileName, code)
  if (first.errors.length === 0) return first.program as unknown as AstNode
  if (allowReturn) {
    const wrapped = parseSync(fileName, `function _() {\n${code}\n}`)
    if (wrapped.errors.length === 0) return wrapped.program as unknown as AstNode
  }
  if (strict) {
    const msg = first.errors[0]?.message ?? 'unknown syntax error'
    throw new Error(`${fileName}: parse error: ${msg}`)
  }
  return null
}

function collectEmbedded(text: string, hits: { pos: number; name: string }[], basePos: number) {
  if (!text.includes('cad')) return
  const ast = parseProgram('embedded.js', text, true, false)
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

function extendScope(parent: ReadonlySet<string>, names: Iterable<string>): Set<string> {
  let next: Set<string> | null = null
  for (const name of names) {
    if ((name === 'cad' || name === 'globalThis') && !parent.has(name)) {
      if (!next) next = new Set(parent)
      next.add(name)
    }
  }
  return next ?? (parent as Set<string>)
}

function collectFromAst(root: AstNode, hits: { pos: number; name: string }[], embedded: boolean, basePos = 0) {
  const push = (node: AstNode, name: string) => hits.push({ pos: basePos + (node.start ?? 0), name })

  const visitChildren = (node: AstNode, shadowed: ReadonlySet<string>) => {
    for (const [k, v] of Object.entries(node)) {
      if (
        k === 'type'
        || k === 'start'
        || k === 'end'
        || k === 'loc'
        || k === 'typeAnnotation'
        || k === 'returnType'
        || k === 'typeParameters'
        || k === 'typeArguments'
        || k === 'superTypeArguments'
        || k === 'implements'
      ) continue
      if (Array.isArray(v)) {
        for (const item of v) if (isAstNode(item)) visit(item, shadowed)
      } else if (isAstNode(v)) {
        visit(v, shadowed)
      }
    }
  }

  const visitPattern = (pattern: AstNode, target: AstNode) => {
    for (const prop of (pattern.properties as AstNode[])) {
      if (prop.type !== 'Property' || !isAstNode(prop.key)) continue
      const name = keyName(prop.key, Boolean(prop.computed))
      if (name) {
        push(target, name)
      } else if (prop.computed) {
        const keyExpr = unwrap(prop.key)
        if (keyExpr.type === 'Identifier' && keyExpr.name === DYN_ID) push(target, dynamic)
        else if (keyExpr.type === 'TemplateLiteral' && templateToCode(keyExpr).includes(DYN_ID)) push(target, dynamic)
      }
    }
  }

  const visit = (node: AstNode, shadowed: ReadonlySet<string>) => {
    if (
      node.type === 'JSXText'
      || node.type === 'TSInterfaceDeclaration'
      || node.type === 'TSTypeAliasDeclaration'
      || node.type === 'TSDeclareFunction'
      || (node.type.startsWith('TSType') && node.type !== 'TSTypeAssertion')
      || node.declare === true
    ) {
      return
    }
    if (node.type === 'JSXAttribute' && isAstNode(node.value) && node.value.type === 'Literal') {
      return
    }
    if (node.type === 'JSXMemberExpression' && isAstNode(node.object) && isAstNode(node.property) && isJsxCadNamespace(node.object, shadowed)) {
      if (typeof node.property.name === 'string') push(node.object, node.property.name)
      return
    }
    if (node.type === 'Program' && Array.isArray(node.body)) {
      const bindings = new Set<string>()
      collectBlockBindings(node.body as AstNode[], bindings)
      for (const stmt of node.body as AstNode[]) collectHoistedVars(stmt, bindings)
      visitChildren(node, extendScope(shadowed, bindings))
      return
    }
    if ((node.type === 'BlockStatement' || node.type === 'TSModuleBlock' || node.type === 'StaticBlock') && Array.isArray(node.body)) {
      const bindings = new Set<string>()
      collectBlockBindings(node.body as AstNode[], bindings)
      // Namespace bodies and class static blocks are `var` scopes of their own.
      if (node.type !== 'BlockStatement') for (const stmt of node.body as AstNode[]) collectHoistedVars(stmt, bindings)
      visitChildren(node, extendScope(shadowed, bindings))
      return
    }
    if (node.type === 'SwitchStatement' && Array.isArray(node.cases)) {
      // All `case` clauses share one block scope; the discriminant is evaluated outside it.
      const bindings = new Set<string>()
      for (const c of node.cases) if (isAstNode(c) && Array.isArray(c.consequent)) collectBlockBindings(c.consequent as AstNode[], bindings)
      if (isAstNode(node.discriminant)) visit(node.discriminant, shadowed)
      const caseScope = extendScope(shadowed, bindings)
      for (const c of node.cases) if (isAstNode(c)) visit(c, caseScope)
      return
    }
    if (node.type === 'FunctionDeclaration' || node.type === 'FunctionExpression' || node.type === 'ArrowFunctionExpression') {
      const bindings = new Set<string>()
      if (node.type === 'FunctionExpression' && isAstNode(node.id)) collectPatternNames(node.id, bindings)
      if (Array.isArray(node.params)) {
        for (const param of node.params) if (isAstNode(param)) collectPatternNames(param, bindings)
      }
      if (isAstNode(node.body) && node.body.type === 'BlockStatement' && Array.isArray(node.body.body)) {
        for (const stmt of node.body.body as AstNode[]) collectHoistedVars(stmt, bindings)
      }
      const fnScope = extendScope(shadowed, bindings)
      if (Array.isArray(node.params)) {
        for (const param of node.params) if (isAstNode(param)) visit(param, fnScope)
      }
      if (isAstNode(node.body)) visit(node.body, fnScope)
      return
    }
    if (node.type === 'ClassExpression' && isAstNode(node.id)) {
      const bindings = new Set<string>()
      collectPatternNames(node.id, bindings)
      visitChildren(node, extendScope(shadowed, bindings))
      return
    }
    if (node.type === 'ForOfStatement' || node.type === 'ForInStatement') {
      const bindings = new Set<string>()
      if (isAstNode(node.left)) collectDeclBindings(node.left, bindings)
      const loopScope = extendScope(shadowed, bindings)
      // The head's `let`/`const` names are already in scope (TDZ) while the right side is evaluated.
      if (isAstNode(node.right)) visit(node.right, loopScope)
      if (isAstNode(node.left)) visit(node.left, loopScope)
      if (isAstNode(node.body)) visit(node.body, loopScope)
      return
    }
    if (node.type === 'ForStatement') {
      const bindings = new Set<string>()
      if (isAstNode(node.init)) collectDeclBindings(node.init, bindings)
      const loopScope = extendScope(shadowed, bindings)
      if (isAstNode(node.init)) visit(node.init, loopScope)
      if (isAstNode(node.test)) visit(node.test, loopScope)
      if (isAstNode(node.update)) visit(node.update, loopScope)
      if (isAstNode(node.body)) visit(node.body, loopScope)
      return
    }
    if (node.type === 'CatchClause') {
      const bindings = new Set<string>()
      if (isAstNode(node.param)) collectPatternNames(node.param, bindings)
      const catchScope = extendScope(shadowed, bindings)
      if (isAstNode(node.param)) visit(node.param, catchScope)
      if (isAstNode(node.body)) visit(node.body, catchScope)
      return
    }
    if (node.type === 'MemberExpression' && isAstNode(node.object) && isAstNode(node.property) && isCadNamespace(node.object, shadowed)) {
      if (node.computed) {
        const arg = unwrap(node.property)
        const lit = staticString(arg)
        if (lit !== null) {
          if (lit.includes(DYN_ID)) push(node.object, dynamic)
          else if (identRe.test(lit)) push(node.object, lit)
        } else if (arg.type === 'Identifier' && arg.name === DYN_ID) {
          push(node.object, dynamic)
        } else if (arg.type === 'TemplateLiteral' && templateToCode(arg).includes(DYN_ID)) {
          push(node.object, dynamic)
        }
      } else {
        const name = keyName(node.property, false)
        if (name && (name === DYN_ID || !(embedded && isBareEmbeddedMember(root, node)))) {
          push(node.object, name === DYN_ID ? dynamic : name)
        }
      }
    } else if (
      (node.type === 'VariableDeclarator' && isAstNode(node.id) && node.id.type === 'ObjectPattern' && isAstNode(node.init) && isCadNamespace(node.init, shadowed))
      || (node.type === 'AssignmentExpression' && node.operator === '=' && isAstNode(node.left) && node.left.type === 'ObjectPattern' && isAstNode(node.right) && isCadNamespace(node.right, shadowed))
    ) {
      const pattern = (node.type === 'VariableDeclarator' ? node.id : node.left) as AstNode
      const target = (node.type === 'VariableDeclarator' ? node.init : node.right) as AstNode
      visitPattern(pattern, target)
    } else if (!embedded && node.type === 'Literal' && typeof node.value === 'string') {
      collectEmbedded(node.value, hits, node.start ?? 0)
      return
    } else if (!embedded && node.type === 'TemplateLiteral') {
      collectEmbedded(templateToCode(node), hits, node.start ?? 0)
      for (const expr of (node.expressions as AstNode[])) visit(expr, shadowed)
      return
    }
    visitChildren(node, shadowed)
  }

  visit(root, new Set())
}

function uses(source: string, fileName = 'script.ts', strict = true): string[] {
  const ast = parseProgram(fileName, source, true, strict)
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
    'cad["no" + "te"]("a")',
    '`cad[${"note"}]`',
    "`cad[${'note'}]`",
    'const { note } = cad',
    'const { note: n } = cad',
    'const { ["note"]: n } = cad',
    'const { ["no" + "te"]: n } = cad',
    'const { note: n = fallback } = cad',
    'const { note } = globalThis.cad',
    'const { note } = globalThis["cad"]',
    '(cad).note()',
    '(globalThis.cad).note()',
    'globalThis.cad.note()',
    'globalThis["cad"].note()',
    'globalThis?.cad?.note()',
    '(<any>cad).note()',
    '<void>cad.note()',
    'declare const cad: { note(): void }; cad.note()',
    'try {} catch ({ x = cad.note() }) {}',
    '1/cad.note()',
    'a-cad.note()',
    'cad/*c*/.note()',
    'cad.note?.("a")',
    'cad.note.call(null, "a")',
    'f(...cad.note("a"))',
    `'cad.note("a")'`,
    'export const X = () => <cad.note />',
    'declare let cad: any; cad.note()',
    'declare global { const cad: any }\ncad.note()',
    'declare global { var cad: any }\ncad.note()',
    'declare namespace globalThis { var cad: any }\ncad.note()',
    'import type { cad } from "./x"; cad.note()',
    'import { type cad } from "./x"; cad.note()',
    'export {}; declare const cad: any; function f() { cad.note() }',
    'for (const cad of xs) {} cad.note()',
    'switch (cad.note()) { case 1: const cad = mk() }',
    'function f() { var cad = mk() } cad.note()',
    'function f() { { let cad = mk() } cad.note() }',
    'function f() { const g = () => { var cad = mk() }; cad.note() }',
    'namespace N { var cad = mk() } cad.note()',
    'class A { static { var cad = mk() } } cad.note()',
    'const C = class cad { note() {} }; cad.note()',
  ]
  for (const script of written) assert.deepEqual(uses(script, script.includes('<cad.') ? 'x.tsx' : 'x.ts'), ['note'], script)
  assert.deepEqual(uses('const { open, note: n, ...rest } = cad'), ['open', 'note'])
  assert.deepEqual(uses('`const u = "http://x"; return cad.note()`'), ['note'])
  assert.deepEqual(uses('export const X = () => <button onClick={() => cad.note()} />', 'x.tsx'), ['note'])
})

test('comments, prose, paths, shadowed bindings, JSX text, and unrelated bindings are ignored', () => {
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
    'function f(cad: { note(): void }) { cad.note() }',
    'export const cad = { note() {} }; cad.note()',
    'for (const cad of [{ note() {} }]) cad.note()',
    'if (true) { var cad = { note() {} } } cad.note()',
    'class A { m(cad) { cad.note() } }',
    'class A { constructor(private cad: X) { cad.note() } }',
    'export function cad() {} cad.note()',
    'enum cad { note } cad.note',
    'import { cad } from "./x"; cad.note()',
    'function f() { if (x) { var cad = mk() } cad.note() }',
    'function f() { for (var cad of xs) {} cad.note() }',
    'for (const cad of cad.list()) {}',
    'for (const cad in xs) { cad.note() }',
    'for (let cad = mk(); ; ) cad.note()',
    'switch (x) { case 1: const cad = mk(); cad.note() }',
    'switch (x) { case 1: let cad = mk(); break; default: cad.note() }',
    'namespace N { export const cad = mk(); cad.note() }',
    'namespace N { var cad = mk(); cad.note() }',
    'class A { static { var cad = mk(); cad.note() } }',
    'const C = class cad { note() { cad.note() } }',
    'const C = class cad extends cad.note() {}',
    'let x: typeof cad.note',
    'export const X = () => <div>cad.note()</div>',
    'export const X = () => <div title="cad.note()" />',
  ]
  // Some entries above (`cad.5`, `C:\bin\cad.exe`, `this.#cad.note()`) are deliberately non-module snippets.
  for (const script of written) assert.deepEqual(uses(script, script.includes('<') ? 'x.tsx' : 'x.ts', false), [], script)
  assert.deepEqual(uses('const { ok } = cad.open("a").summary()'), ['open'])
})

test('a member built while the script runs is reported, not read as a name', () => {
  const written = ['`return cad.${n}("a")`', '`cad?.${n}`', '`cad["${n}"]("a")`', '`cad[\\`${n}\\`]`', '`cad.${"note"}`', '`cad[${n}]`']
  for (const script of written) assert.deepEqual(uses(script), [dynamic], script)
  assert.deepEqual(uses('cad.$("a"); cad["$y"]'), ['$', '$y'])
})

test('parse errors fail loudly instead of silently returning no hits', () => {
  assert.throws(() => uses('cad.note(); const x = ;', 'broken.ts', true), /broken\.ts: parse error/)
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
  const allHits = files.flatMap((file) => uses(readFileSync(file, 'utf8'), file, true).map((name) => ({ file, name })))
  assert.ok(allHits.length > 0, 'expected real cad.* calls under web/')
  const wrong = allHits
    .filter(({ name }) => !known.has(name))
    .map(({ file, name }) => `${path.relative(here, file)}: cad.${name}${problem(name)}`)
  assert.deepEqual(wrong, [])
})

