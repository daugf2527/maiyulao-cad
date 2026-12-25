#!/usr/bin/env node
// Stands in for the maiyulao-cad CLI in the tests of the chat. It runs no scripts: it says back what it got.
import { appendFileSync, readdirSync, writeFileSync } from 'node:fs'
import { createInterface } from 'node:readline'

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
    if (code.includes('HANG')) return
    if (code.includes('CRASH')) process.exit(1)
    // Like the real one, it hears nothing while a script runs.
    if (code.includes('SLOW')) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 600)
    if (code.includes('WRITE')) writeFileSync('extra.dxf', 'x')
    const answer = code.includes('LONG') ? { ok: true, result: 'x'.repeat(30_000) }
      : code.includes('WRONG') ? { ok: false, error: JSON.stringify({ message: 'x is not defined', snippet: '1 | x', stack: ['much'] }) }
      : code.includes('ODD') ? { ok: true, result: 'one\u2028two' }
      : code.includes('WHERE') ? { ok: false, error: JSON.stringify({ message: `No such file: ${process.cwd()}/other.dwg` }) }
      : { ok: true, result: { folder: process.cwd(), code, files: readdirSync('.') }, stats: { much: true } }
    send({ content: [{ type: 'text', text: JSON.stringify(answer) }] })
  })
}
