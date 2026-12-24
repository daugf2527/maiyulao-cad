import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, readdirSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, before, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Doc, Drawing, EditResult, Entity, LayerInfo, Properties, SnapGeometry } from '../shared/types.ts'

/**
 * Starts the page the way a person does and asks the real CLI through it. The other tests never need the CLI,
 * so run this one with `npm run test:cli`. It fails when the CLI is missing.
 */
const root = fileURLToPath(new URL('..', import.meta.url))
const temp = mkdtempSync(path.join(tmpdir(), 'web-smoke-'))
// Vite allows one page for each folder. The person who runs this may have theirs open already.
const vite = spawn(process.execPath, [path.join(root, 'node_modules/vite/bin/vite.js'), '--port=0', '--bypass-lock'], {
  cwd: root,
  env: { ...process.env, TMPDIR: temp, NO_COLOR: '1' },
  stdio: ['pipe', 'pipe', 'inherit'],
})
let address = ''

before(async () => {
  let seen = ''
  for await (const piece of vite.stdout) {
    seen += String(piece)
    const found = /http:\/\/[\d.]+:\d+/.exec(seen)?.[0]
    if (found) {
      address = found
      break
    }
  }
  assert.ok(address, `The page did not start: ${seen}`)
}, { timeout: 30_000 })

after(() => {
  vite.kill('SIGKILL')
  rmSync(temp, { recursive: true, force: true })
})

async function ask(url: string, init: RequestInit = {}) {
  const headers = { 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin', 'sec-fetch-mode': 'cors' }
  const answer = await fetch(`${address}/api${url}`, { ...init, headers })
  if (!answer.ok) assert.fail(`${url}: ${answer.status} ${await answer.text()}`)
  return answer
}
const get = async <T>(url: string) => (await ask(url)).json() as Promise<T>
const post = (url: string, body?: object) => ask(url, { method: 'POST', body: body && JSON.stringify(body) })
const open = async (sample: string) => (await (await post(`/samples?name=${sample}`)).json()) as Doc

const line = { type: 'line', from: [10, 10], to: [60, 10] }
const FILES = {
  pdf: '%PDF', 'pdf-all': '%PDF', svg: '<?xml', png: '\u0089PNG', 'csv-blocks': '', 'csv-layers': '', 'notes-dwg': 'AC10', 'notes-dxf': '  0', drawing: 'AC10',
}

test('a drawing is read, changed, compared and saved', { timeout: 90_000 }, async () => {
  const doc = await open('architectural_example-imperial.dwg')
  const sheet = `/docs/${doc.id}`
  const model = '?layout=Model'

  const picture = await get<Drawing>(`${sheet}/drawing${model}`)
  assert.ok(picture.svg.includes('<svg') && picture.elements > 0)
  await Promise.all(['inspect', 'layers', 'measure', 'rooms', 'audit'].map((name) => get(`${sheet}/${name}${model}`)))
  assert.ok((await get<LayerInfo[]>(`${sheet}/layer-table`)).some(({ name }) => name === '0'))
  assert.ok(Object.keys(await get<Properties>(`${sheet}/properties`)).length > 0)
  assert.ok(Object.keys(await get<SnapGeometry>(`${sheet}/snap${model}`)).length > 0)
  // A tab and a zero in a search must not reach the CLI as they are.
  await get(`${sheet}/search${model}&text=A%09B%00`)

  const { doc: next, skipped } = (await (await post(`${sheet}/edit`, { action: { op: 'add', layer: '0', shapes: [line] }, targets: [] })).json()) as EditResult
  assert.deepEqual(skipped, [])
  const { entities } = await get<{ entities: Entity[] }>(`/docs/${next.id}/at${model}&bbox=9,9,61,11`)
  const added = entities.find(({ etype, length }) => etype === 'LINE' && Math.abs(length - 50) < 1e-6)
  assert.ok(added)
  const moved = await post(`/docs/${next.id}/edit`, { action: { op: 'move', delta: [0, 5] }, targets: [{ handle_hex: added.handle_hex, etype: added.etype }] })
  const last = ((await moved.json()) as EditResult).doc

  const versions = `before=${doc.id}&after=${last.id}&layout=Model`
  await get(`/diff?${versions}`)
  assert.ok((await (await post(`/diff/pdf?${versions}`)).text()).startsWith('%PDF'))
  const notes = [{ x: 10, y: 10, message: '检查 this' }]
  await Promise.all(
    Object.entries(FILES).map(async ([kind, start]) => {
      const answer = await post(`/docs/${last.id}/export`, { kind, layout: 'Model', notes, includeAudit: false })
      const text = Buffer.from(await answer.arrayBuffer()).toString('latin1')
      assert.ok(text.length > 0 && text.startsWith(start), `${kind}: ${JSON.stringify(text.slice(0, 20))}`)
    }),
  )
  // Files that only one answer needed are gone.
  const [workDir] = readdirSync(temp).filter((name) => name.startsWith('maiyulao-web-'))
  const left = readdirSync(path.join(temp, workDir!), { recursive: true }).filter((name) => String(name).includes('.'))
  assert.equal(left.length, 3, left.join(', '))
})

test('every drawing is deleted when the program is stopped', { timeout: 20_000, skip: process.platform === 'win32' && 'Windows has no SIGTERM' }, async () => {
  assert.ok(readdirSync(temp).some((name) => name.startsWith('maiyulao-web-')))
  // Several commands are in the middle of their work, and would write into the folder again.
  const { id } = await open('canteen.dwg')
  const busy = ['pdf', 'svg', 'notes-dwg', 'notes-dxf'].map((kind) => post(`/docs/${id}/export`, { kind, layout: 'Model' }).catch(() => {}))
  await new Promise((resolve) => setTimeout(resolve, 150))
  vite.kill('SIGTERM')
  await once(vite, 'exit')
  await Promise.all(busy)
  assert.deepEqual(readdirSync(temp).filter((name) => name.startsWith('maiyulao-web-')), [])
})
