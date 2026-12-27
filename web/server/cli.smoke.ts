import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs'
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
const aiLog = path.join(temp, 'ai.log')
// Vite allows one page for each folder. The person who runs this may have theirs open already.
const vite = spawn(process.execPath, [path.join(root, 'node_modules/vite/bin/vite.js'), '--port=0', '--bypass-lock'], {
  cwd: root,
  // The chat gets a stand-in for the AI program, so this needs no plan. The CAD program behind its tools is the real one.
  env: { ...process.env, TMPDIR: temp, NO_COLOR: '1', STAND_IN_LOG: aiLog, MAIYULAO_CLAUDE_BIN: path.join(root, 'server/assistant/testing/claude.mjs') },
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

test('a pattern has the lines it should have, and a corner is trimmed', { timeout: 60_000 }, async () => {
  const doc = await open('title_block-iso.dwg')
  const edit = async (id: string, action: object, targets: object[] = []) => (await (await post(`/docs/${id}/edit`, { action, targets })).json()) as EditResult
  // Next to the sheet, but not so far that the picture leaves small parts out.
  const [x, y] = [1000, 0]
  const square = [[x, y], [x + 100, y], [x + 100, y + 100], [x, y + 100]]
  // This DWG has $MEASUREMENT=0 (imperial patterns) even though $INSUNITS=4 (mm).
  // Convert the 1/8-inch ANSI31 spacing to millimetres for the 4x pattern.
  const fill = { type: 'hatch', points: square, bulges: [0, 0, 0, 0], holes: [], hole_bulges: [], pattern: 'ANSI31', pattern_scale: 4 * 25.4, pattern_angle: 0 }
  const lines = [{ type: 'line', from: [x + 0.3, y + 200.1], to: [x + 90.3, y + 260.1] }, { type: 'line', from: [x + 10.3, y + 256.7], to: [x + 70.3, y + 196.7] }]
  const made = await edit(doc.id, { op: 'add', layer: '0', shapes: [fill, ...lines] })

  const { svg } = await get<Drawing>(`/docs/${made.doc.id}/drawing?layout=Model`)
  const strokes = Math.max(...[...svg.matchAll(/ d="([^"]*)"/g)].map(([, d]) => (/^(M[\d.\s-]+L[\d.\s-]+)+$/.test(d!) ? d!.split('M').length - 1 : 0)))
  // The 100 mm square spans 141.4 mm across lines spaced 12.7 mm apart.
  assert.ok(strokes >= 10 && strokes <= 12, `${strokes} lines`)

  const near = async (id: string) => (await get<{ entities: Entity[] }>(`/docs/${id}/at?layout=Model&bbox=${x},${y + 190},${x + 100},${y + 270}`)).entities.filter(({ etype }) => etype === 'LINE')
  const [one, two] = (await near(made.doc.id)).sort((a, b) => a.bbox[0] - b.bbox[0])
  const meet = [x + 40.26, y + 226.74]
  const cut = (line: Entity, [dx, dy]: number[], pick: number[]) =>
    ({ op: 'trim', handle_hex: line.handle_hex, across: [[meet[0]! - dx!, meet[1]! - dy!], [meet[0]! + dx!, meet[1]! + dy!]], pick })
  const cuts = [cut(one!, [-0.002, 0.003], [x + 87.3, y + 258.1]), cut(two!, [0.002, 0.002], [x + 67.3, y + 199.7])]
  const { doc: trimmed, skipped } = await edit(made.doc.id, { op: 'cuts', cuts }, [one!, two!].map(({ handle_hex, etype }) => ({ handle_hex, etype })))
  assert.deepEqual(skipped, [])
  const rest = await near(trimmed.id)
  // Both lines end at the crossing, and the helper lines are gone.
  assert.equal(rest.length, 2)
  assert.ok(rest.every(({ bbox }) => Math.abs(bbox[2] - meet[0]!) < 0.01))
})

test('the AI gets real numbers, also after a change, and cannot leave its folder', { timeout: 90_000 }, async () => {
  const doc = await open('architectural_example-imperial.dwg')
  const chat = randomUUID()
  const count = 'return doc.rawEntities({ type: "LINE", layer: "0" }).length'
  const answers = async (id: string, question: string) => {
    const text = await (await post(`/docs/${id}/ask`, { chat, question, layout: 'Model', selected: [], service: 'Anthropic' })).text()
    assert.match(text, /\{"type":"end"\}\n$/)
    const log = readFileSync(aiLog, 'utf8').trim().split('\n').map((entry) => JSON.parse(entry) as { tool?: string; result: { content: { text: string }[]; isError?: boolean } })
    return log.filter(({ tool }) => tool).map(({ result }) => ({ text: result.content[0]!.text, isError: result.isError === true }))
  }
  const [look, before, outside] = await answers(doc.id, `USE look USE ask \`${count}\` USE ask \`return cad.open(${JSON.stringify(path.join(root, '../tests/fixtures/public_dwgs/canteen.dwg'))})\``)
  const seen = JSON.parse(look!.text) as { file: string; unit: string; objects: number; layers: object[] }
  assert.equal(seen.file, doc.name)
  assert.ok(seen.objects > 0 && seen.layers.length > 0 && seen.unit !== 'unknown')
  assert.ok(outside!.isError, outside!.text)

  // The real program can write files, also over the drawing it has open. The next script must not see that.
  const one = JSON.stringify({ units: 'mm', entities: [{ type: 'line', start: [0, 0], end: [1, 1], layer: '0' }] })
  const harm = `USE ask \`cad.create(${one}, "extra.dxf"); return cad.note("extra.dxf", doc.path, [{ x: 1, y: 1, message: "x" }]).ok\``
  const [bad, afterBad, lookAgain] = (await answers(doc.id, `${harm} USE ask \`${count}\` USE look`)).slice(-3)
  assert.equal(bad!.text, 'true', 'the script did write over it')
  assert.equal(afterBad!.text, before!.text)
  assert.equal(lookAgain!.text, look!.text)

  const { doc: next } = (await (await post(`/docs/${doc.id}/edit`, { action: { op: 'add', layer: '0', shapes: [line] }, targets: [] })).json()) as EditResult
  const after = (await answers(next.id, `USE ask \`${count}\``)).at(-1)
  assert.equal(Number(after!.text), Number(before!.text) + 1)
})

test('a text with several lines is still there after saving and opening again', { timeout: 60_000 }, async () => {
  const doc = await open('title_block-iso.dwg')
  const value = 'First {line}\n第二行 \\P\n\n2^16 50%'
  const shapes = [{ type: 'mtext', at: [1000, 0], value, height: 5, width: 200 }]
  const made = (await (await post(`/docs/${doc.id}/edit`, { action: { op: 'add', layer: '0', color: 1, shapes }, targets: [] })).json()) as EditResult
  const saved = await (await post(`/docs/${made.doc.id}/export`, { kind: 'drawing', layout: 'Model', notes: [], includeAudit: false })).arrayBuffer()
  const again = (await (await ask('/docs?name=again.dwg', { method: 'POST', body: saved })).json()) as Doc
  const { entities } = await get<{ entities: Entity[] }>(`/docs/${again.id}/at?layout=Model&bbox=900,-100,1300,200&many=1`)
  assert.deepEqual(entities.map(({ etype }) => etype), ['MTEXT'])
  // `query` leaves the empty line out, but the file has it.
  assert.equal(entities[0]!.text, value.replace('\n\n', '\n'))
  const { own } = await get<Properties>(`/docs/${again.id}/properties`)
  assert.equal(own[entities[0]!.handle_hex]?.text, value)
})

test('every drawing is deleted when the program is stopped', { timeout: 20_000, skip: process.platform === 'win32' && 'Windows has no SIGTERM' }, async () => {
  assert.ok(readdirSync(temp).some((name) => name.startsWith('maiyulao-web-')))
  // Several commands are in the middle of their work, and would write into the folder again.
  const { id } = await open('canteen.dwg')
  const busy = ['pdf', 'svg', 'notes-dwg', 'notes-dxf'].map((kind) => post(`/docs/${id}/export`, { kind, layout: 'Model' }).catch(() => {}))
  const answer = await post(`/docs/${id}/ask`, { chat: randomUUID(), question: 'FOREVER', layout: 'Model', selected: [], service: 'Anthropic' })
  await answer.body!.getReader().read()
  const log = () => readFileSync(aiLog, 'utf8').trim().split('\n').map((entry) => JSON.parse(entry) as { pid?: number; cwd?: string; purge?: string })
  const { pid, cwd } = log().findLast((entry) => entry.pid)!
  vite.kill('SIGTERM')
  await once(vite, 'exit')
  await Promise.all(busy)
  assert.deepEqual(readdirSync(temp).filter((name) => name.startsWith('maiyulao-web-')), [])
  // Vite can exit before the OS has reaped its child. Wait for both cleanup events.
  const gone = () => {
    try {
      process.kill(pid!, 0)
      return false
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ESRCH') throw error
      return true
    }
  }
  const purged = () => log().some(({ purge }) => purge === cwd)
  for (let i = 0; i < 50 && !(gone() && purged()); i++) await new Promise((resolve) => setTimeout(resolve, 50))
  assert.ok(gone(), 'AI helper still running after shutdown')
  assert.ok(purged(), 'chat purge missing after shutdown')
})
