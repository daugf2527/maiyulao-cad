#!/usr/bin/env node
// Stands in for the maiyulao-cad CLI in the tests of the chat. It says back what a script of `ask` got, and runs a script
// of `draw` with a small `cad.Drawing` of its own.
import { spawnSync } from 'node:child_process'
import { appendFileSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { createInterface } from 'node:readline'

// Installed with npm, the CLI is a small program that starts the real one and hears nothing until it ends.
if (process.env.STAND_IN_WRAPPED === '1') {
  spawnSync(process.execPath, process.argv.slice(1), { stdio: 'inherit', env: { ...process.env, STAND_IN_WRAPPED: '0' } })
  process.exit(0)
}
/** The few calls of `cad.Drawing` that the tests use. `raw` gives any object as the real one would have it. */
class Drawing {
  entities = []
  operations = []
  constructor({ units }) {
    this.units = units
  }
  raw(entity) {
    this.entities.push(entity)
    return this
  }
  line(a, b, c, d, opts) {
    return Array.isArray(a) ? this.raw({ type: 'line', from: a, to: b, ...c }) : this.raw({ type: 'line', from: [a, b], to: [c, d], ...opts })
  }
  rect(x, y, w, h, opts) {
    return this.raw({ type: 'polyline', points: [[x, y], [x + w, y], [x + w, y + h], [x, y + h]], closed: true, ...opts })
  }
  polyline(points, opts) {
    return this.raw({ type: 'polyline', points, closed: false, ...opts })
  }
  circle(x, y, radius, opts) {
    return this.raw({ type: 'circle', center: [x, y], radius, ...opts })
  }
  arc(x, y, radius, start_deg, end_deg, opts) {
    return this.raw({ type: 'arc', center: [x, y], radius, start_deg, end_deg, ...opts })
  }
  text(x, y, value, { rotation = 0, ...opts } = {}) {
    return this.raw({ type: 'text', at: [x, y], value, height: 2.5, rotation_deg: rotation, ...opts })
  }
  hatch(points, opts) {
    return this.raw({ type: 'hatch', points, ...opts })
  }
  linearDim(from, to, opts) {
    return this.raw({ type: 'dimension', from, to, mode: 'linear', axis: 'x', ...opts })
  }
  fillet() {
    this.operations.push({ op: 'fillet' })
    return this
  }
  toSpec() {
    return { units: this.units, layers: [], entities: this.entities, ...(this.operations.length > 0 && { operations: this.operations }) }
  }
}

function drawn(code) {
  const old = process.env.STAND_IN_NO_SPEC === '1' ? class {} : Drawing
  try {
    return { ok: true, result: new Function('cad', code)({ Drawing: old, open: () => ({}) }) }
  } catch (error) {
    return { ok: false, error: JSON.stringify({ error_code: 'RUNTIME_ERROR', message: error.message, location: { line: 1 }, snippet: '1 | …' }) }
  }
}

const [verb, file] = process.argv.slice(2)
const out = process.argv.find((arg) => arg.startsWith('--out='))?.slice(6)
if (process.env.STAND_IN_NO_FILE === '1' && verb !== 'mcp') {
  console.log(JSON.stringify({ ok: false, error_code: 'FILE_NOT_FOUND', message: `FileNotFound: ${file}` }))
  process.exit(1)
} else if (verb === '--version') {
  console.log(JSON.stringify({ ok: true, version: '13.3.0' }))
} else if (verb === 'inspect') {
  console.log(JSON.stringify({ ok: true, inspect: { layouts: [{ name: 'Model' }, { name: 'A1' }], visible_entities: 3, entity_types: { LINE: 3 }, layers_counts: { Wall: 3 }, bbox: { width: 10, height: 5 }, texts: process.env.STAND_IN_TEXT ? [{ height: Number(process.env.STAND_IN_TEXT) }] : [] } }))
} else if (verb === 'measure') {
  console.log(JSON.stringify({ ok: true, units: { name: 'Millimeters', to_meters: 0.001 }, by_block: [{ block: 'DOOR', count: 12, layers: ['door'] }] }))
} else if (verb === 'eval') {
  console.log(JSON.stringify({ ok: true, result: [{ name: '0', color: 7 }, { name: 'Wall', color: 1 }, { name: 'Off', color: 1, hidden: true }] }))
} else if (verb === 'annotate' && process.argv.includes('--edit')) {
  // It writes the new objects below what was there, one on each line.
  const { operations, dimension_styles = [], allow_lossy } = JSON.parse(readFileSync(0, 'utf8'))
  if (process.env.STAND_IN_EDIT_MS) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, Number(process.env.STAND_IN_EDIT_MS))
  const fail = (error_code, message) => {
    console.log(JSON.stringify({ ok: false, error_code, message }))
    process.exit(1)
  }
  if (process.env.STAND_IN_CHECK_STRICT === '1') {
    appendFileSync(process.env.STAND_IN_LOG, `${JSON.stringify({ allow_lossy })}\n`)
  }
  if (process.env.STAND_IN_LOSSY) {
    appendFileSync(process.env.STAND_IN_LOG, `${JSON.stringify({ lossy: operations.length })}\n`)
    fail('LOSSY_WRITE_REFUSED', 'objects(14), xdata(2)')
  }
  if (process.env.STAND_IN_EDIT_FAILS) fail('IO_ERROR', 'No room on the disk')
  const orderAt = operations.findIndex(({ op }) => op === 'draw_order')
  if (orderAt >= 0 && process.env.STAND_IN_REFUSE_ORDER === 'index') {
    fail('INVALID_ARGS', `InvalidArgs: operations[${orderAt}]: draw_order unsupported`)
  }
  if (orderAt >= 0 && process.env.STAND_IN_REFUSE_ORDER === 'code') {
    fail('EDIT_ORDER', 'draw_order refused on this drawing')
  }
  if (operations.some(({ value }) => value === 'BROKEN')) fail('INVALID_ARGS', 'InvalidArgs: edit: something here is wrong')
  const wrong = operations.findIndex(({ value }) => value === 'REFUSED')
  if (wrong >= 0) fail('INVALID_ARGS', `InvalidArgs: operations[${wrong}]: this text is refused`)
  writeFileSync(out, readFileSync(file, 'utf8') + [...dimension_styles.map((style) => ({ new_style: style })), ...operations].map((operation) => `${JSON.stringify(operation)}\n`).join(''))
  console.log(JSON.stringify({ ok: true, ...(process.env.STAND_IN_DEGRADED === '1' && { degraded: true }), snapshot_version: 'next' }))
} else if (verb === 'annotate') {
  writeFileSync(out, ['0', 'SECTION', '2', 'HEADER', '9', '$ACADVER', '1', 'AC1032', '9', '$DIMSTYLE', '2', 'Plan', '0', 'ENDSEC', '0', 'SECTION', '2', 'TABLES', '0', 'DIMSTYLE', '2', 'Plan', '140', '250', '0', 'ENDSEC', '0', 'EOF', ''].join('\n'))
  console.log(JSON.stringify({ ok: true }))
} else if (verb === 'query') {
  const line = (handle_hex) => ({ handle_hex, etype: 'LINE', layer: 'Wall', bbox: [0, 0, 5, 0], points: [[0, 0], [5, 0]], closed: false, text: null, length: 5, area: 0 })
  console.log(JSON.stringify(process.argv.includes('--type=INSERT') ? { ok: true, instances: [] } : { ok: true, entities: [line('A1'), line('A2')] }))
} else if (verb === 'mcp') {
  appendFileSync(process.env.STAND_IN_LOG, `${JSON.stringify({ cad: process.pid })}\n`)
  createInterface({ input: process.stdin }).on('line', (line) => {
    const { id, method, params } = JSON.parse(line)
    if (id === undefined) return
    const send = (result) => console.log(JSON.stringify({ jsonrpc: '2.0', id, result }))
    if (process.env.STAND_IN_MUTE_CAD === '1') return
    if (method === 'initialize') return send({})
    if (method === 'tools/list') return send({ tools: process.env.STAND_IN_OLD_CAD === '1' ? [{ name: 'inspect' }] : [{ name: 'cad_eval' }] })
    const { code } = params.arguments
    // The script finds the drawing by this name. What it does to the file comes first, so it is done when the program ends.
    const name = /cad\.open\("([^"]+)"/.exec(code)?.[1]
    // It says what it found before it does any harm.
    const drawing = name && readFileSync(name, 'utf8')
    if (code.includes('OVERWRITE')) writeFileSync(name, 'bad')
    if (code.includes('DELETE')) rmSync(name)
    if (code.includes('RENAME')) {
      writeFileSync('other.dxf', 'bad')
      renameSync('other.dxf', name)
    }
    if (code.includes('LINK')) {
      renameSync(name, 'moved.dxf')
      writeFileSync('moved.dxf', 'bad')
      symlinkSync('moved.dxf', name)
    }
    if (code.includes('FOLDER')) {
      rmSync(name)
      mkdirSync(`${name}/inside`, { recursive: true })
    }
    if (code.includes('EXTRA')) writeFileSync('extra.dxf', 'x')
    if (code.includes('HANG')) return
    if (code.includes('CRASH')) process.exit(1)
    // Like the real one, it hears nothing while a script runs.
    if (code.includes('SLOW')) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 600)
    const files = readdirSync('.')
    const answer = code.includes('new cad.Drawing') ? drawn(code)
      : code.includes('LONG') ? { ok: true, result: 'x'.repeat(30_000) }
      : code.includes('WRONG') ? { ok: false, error: JSON.stringify({ message: 'x is not defined', snippet: '1 | x', stack: ['much'] }) }
      : code.includes('ODD') ? { ok: true, result: 'one\u2028two' }
      : code.includes('WHERE') ? { ok: false, error: JSON.stringify({ message: `No such file: ${process.cwd()}/other.dwg` }) }
      : { ok: true, result: { folder: process.cwd(), code, drawing, files }, stats: { much: true } }
    send({ content: [{ type: 'text', text: JSON.stringify(answer) }] })
  })
}
