#!/usr/bin/env node
// Stands in for the maiyulao-cad CLI in the tests of the chat. It runs no scripts: it says back what it got.
import { spawnSync } from 'node:child_process'
import { appendFileSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { createInterface } from 'node:readline'

// Installed with npm, the CLI is a small program that starts the real one and hears nothing until it ends.
if (process.env.STAND_IN_WRAPPED === '1') {
  spawnSync(process.execPath, process.argv.slice(1), { stdio: 'inherit', env: { ...process.env, STAND_IN_WRAPPED: '0' } })
  process.exit(0)
}
const [verb, file] = process.argv.slice(2)
if (process.env.STAND_IN_NO_FILE === '1' && verb !== 'mcp') {
  console.log(JSON.stringify({ ok: false, error_code: 'FILE_NOT_FOUND', message: `FileNotFound: ${file}` }))
  process.exit(1)
} else if (verb === 'inspect') {
  console.log(JSON.stringify({ ok: true, inspect: { layouts: [{ name: 'Model' }, { name: 'A1' }], visible_entities: 3, entity_types: { LINE: 3 }, layers_counts: { Wall: 3 }, bbox: { width: 10, height: 5 } } }))
} else if (verb === 'measure') {
  console.log(JSON.stringify({ ok: true, units: { name: 'Millimeters', to_meters: 0.001 }, by_block: [{ block: 'DOOR', count: 12, layers: ['door'] }] }))
} else if (verb === 'query') {
  const line = (handle_hex) => ({ handle_hex, etype: 'LINE', layer: 'Wall', bbox: { min_x: 0, min_y: 0, max_x: 5, max_y: 0 }, points: [[0, 0], [5, 0]], closed: false, text: null, length: 5, area: 0 })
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
    const answer = code.includes('LONG') ? { ok: true, result: 'x'.repeat(30_000) }
      : code.includes('WRONG') ? { ok: false, error: JSON.stringify({ message: 'x is not defined', snippet: '1 | x', stack: ['much'] }) }
      : code.includes('ODD') ? { ok: true, result: 'one\u2028two' }
      : code.includes('WHERE') ? { ok: false, error: JSON.stringify({ message: `No such file: ${process.cwd()}/other.dwg` }) }
      : { ok: true, result: { folder: process.cwd(), code, drawing, files }, stats: { much: true } }
    send({ content: [{ type: 'text', text: JSON.stringify(answer) }] })
  })
}
