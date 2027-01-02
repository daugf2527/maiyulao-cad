import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, before, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { EXAMPLE } from './assistant/draw/words.ts'
import { runCli, type Json } from './cli/run.ts'
import { textHeightIn } from './drawing/textHeight.ts'
import type { ChatEvent, DraftResult } from '../shared/chat.ts'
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
  env: { ...process.env, TMPDIR: temp, NO_COLOR: '1', STAND_IN_LOG: aiLog, MAIYULAO_CLAUDE_BIN: path.join(root, 'server/assistant/testing/claude.mjs'), MAIYULAO_AGY_BIN: path.join(temp, 'no-agy') },
  stdio: ['pipe', 'pipe', 'inherit'],
})
let address = ''

before(async () => {
  let seen = ''
  // Leaving the loop must not close the pipe: Vite may still print, and it stops when it cannot.
  for await (const piece of vite.stdout.iterator({ destroyOnReturn: false })) {
    seen += String(piece)
    const found = /http:\/\/[\d.]+:\d+/.exec(seen)?.[0]
    if (found) {
      address = found
      break
    }
  }
  vite.stdout.resume()
  assert.ok(address, `The page did not start: ${seen}`)
}, { timeout: 30_000 })

after(() => {
  vite.kill('SIGKILL')
  // When a test failed, programs that the helper started may still write into the folder for a moment, as in `cleanUp`.
  rmSync(temp, { recursive: true, force: true, maxRetries: 10, retryDelay: 20 })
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
  pdf: '%PDF', 'pdf-all': '%PDF', svg: '<?xml', png: '\u0089PNG', 'csv-blocks': '', 'csv-layers': '', 'notes-dwg': 'AC10', 'notes-dxf': '  0', drawing: 'AC10', dxf: '  0',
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

test('a partial move cannot detach the two outlines of a linked hatch', { timeout: 60_000 }, async () => {
  const doc = await open('map-of-uae.dwg')
  // HATCH 4DCF5 needs both boundaries, as in test_native_safe_edit_p0.py.
  const move = (...handles: string[]) => post(`/docs/${doc.id}/edit`, {
    action: { op: 'move', delta: [5, 0] },
    targets: handles.map((handle_hex) => ({ handle_hex, etype: 'LWPOLYLINE' })),
  })
  await assert.rejects(move('4DCF6'), /EDIT_LINKED/)
  const result = (await (await move('4DCF6', '4DD00')).json()) as EditResult
  assert.deepEqual(result.skipped, [])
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

test('a hatch starts behind a line and DR changes the actual drawing order', { timeout: 60_000 }, async () => {
  const doc = await open('title_block-iso.dwg')
  const edit = async (id: string, action: object, targets: object[] = []) => (await (await post(`/docs/${id}/edit`, { action, targets })).json()) as EditResult
  const render = (id: string) => get<Drawing>(`/docs/${id}/drawing?layout=Model&theme=light`)
  const order = ({ svg }: Drawing) => svg.match(/#ff0000|#0000ff/g)
  const blue = '#0000ff'
  const red = '#ff0000'
  const stroke = { type: 'line', from: [1000, 50], to: [1100, 50] }
  const fill = { type: 'hatch', points: [[1000, 0], [1100, 0], [1100, 100], [1000, 100]], bulges: [0, 0, 0, 0], holes: [], hole_bulges: [], pattern: 'SOLID' }
  const first = await edit(doc.id, { op: 'add', layer: '0', color: 5, shapes: [stroke] })
  const made = await edit(first.doc.id, { op: 'add', layer: '0', color: 1, shapes: [fill] })
  const { entities } = await get<{ entities: Entity[] }>(`/docs/${made.doc.id}/at?layout=Model&bbox=990,-10,1110,110&many=1`)
  const hatch = entities.find(({ etype }) => etype === 'HATCH')!
  const line = entities.find(({ etype }) => etype === 'LINE')!
  const drawing = await render(made.doc.id)
  if (drawing.canOrder === false) {
    assert.deepEqual(order(drawing), [blue, red])
    await assert.rejects(edit(made.doc.id, { op: 'draw_order', to: 'back' }, [hatch]), /EDIT_NEEDS_DRAW_ORDER/)
    return
  }
  assert.deepEqual(order(drawing), [red, blue])
  // A no-op must leave Undo pointing at the hatch itself.
  await assert.rejects(edit(made.doc.id, { op: 'draw_order', to: 'back' }, [hatch]), /EDIT_SAME_ORDER/)
  const front = await edit(made.doc.id, { op: 'draw_order', to: 'front' }, [hatch])
  assert.deepEqual(order(await render(front.doc.id)), [blue, red])
  const under = await edit(front.doc.id, { op: 'draw_order', below: [line.handle_hex] }, [hatch])
  assert.deepEqual(order(await render(under.doc.id)), [red, blue])
  const back = await edit(under.doc.id, { op: 'draw_order', to: 'back' }, [line])
  assert.deepEqual(order(await render(back.doc.id)), [blue, red])
  const erased = await edit(back.doc.id, { op: 'delete' }, [line])
  assert.deepEqual(order(await render(erased.doc.id)), [red])
})

test('the AI gets real numbers, also after a change, and cannot leave its folder', { timeout: 90_000 }, async () => {
  const doc = await open('architectural_example-imperial.dwg')
  const chat = randomUUID()
  const count = 'return doc.rawEntities({ type: "LINE", layer: "0" }).length'
  const answers = async (id: string, question: string) => {
    const text = await (await post(`/docs/${id}/ask`, { chat, turn: randomUUID(), after: [], question, layout: 'Model', selected: [], service: 'Anthropic' })).text()
    const end = JSON.parse(text.trimEnd().split('\n').at(-1)!) as { type: string; problem?: string }
    assert.equal(end.type, 'end')
    assert.equal(end.problem, undefined)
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
  const harm = `USE ask \`cad.create(${one}, "extra.dxf"); return cad.annotate("extra.dxf", doc.path, [{ x: 1, y: 1, message: "x" }]).ok\``
  const [bad, afterBad, lookAgain] = (await answers(doc.id, `${harm} USE ask \`${count}\` USE look`)).slice(-3)
  assert.equal(bad!.text, 'true', 'the script did write over it')
  assert.equal(afterBad!.text, before!.text)
  assert.equal(lookAgain!.text, look!.text)

  const { doc: next } = (await (await post(`/docs/${doc.id}/edit`, { action: { op: 'add', layer: '0', shapes: [line] }, targets: [] })).json()) as EditResult
  const after = (await answers(next.id, `USE ask \`${count}\``)).at(-1)
  assert.equal(Number(after!.text), Number(before!.text) + 1)
})

/** An answer that takes long has empty lines too, which only keep the connection open. */
const eventsIn = (text: string) => text.split('\n').filter(Boolean).map((one) => JSON.parse(one) as ChatEvent)

/** The stand-in runs one `draw` with this script. */
const scriptQuestion = (title: string, code: string) => `USE draw \`${JSON.stringify({ title, code })}\``

/** A chat on a new drawing in mm. Gives what `draw` told the AI, and the events of the page. */
async function drawer() {
  const doc = (await (await post('/docs/new?units=mm')).json()) as Doc
  const chat = randomUUID()
  const turns: string[] = []
  const draw = async (code: string) => {
    const turn = randomUUID()
    const text = await (await post(`/docs/${doc.id}/ask`, { chat, turn, after: [...turns], layout: 'Model', selected: [], service: 'Anthropic', draws: true, question: scriptQuestion('Room', code) })).text()
    turns.push(turn)
    const log = readFileSync(aiLog, 'utf8').trim().split('\n').map((entry) => JSON.parse(entry) as { tool?: string; result: { content: { text: string }[]; isError?: boolean } })
    const { result } = log.findLast(({ tool }) => tool === 'draw')!
    const events = eventsIn(text)
    return { said: result.content[0]!.text, isError: result.isError === true, events, draft: events.find((event) => event.type === 'draft') }
  }
  const keep = async (draft: ChatEvent | undefined) => {
    assert.ok(draft?.type === 'draft')
    return ((await (await post(`/chats/${chat}/drafts/${draft.draft}`, { doc: doc.id, last: draft.steps })).json()) as DraftResult).doc!
  }
  return { doc, draw, keep }
}
const dxfOf = async (id: string) => (await post(`/docs/${id}/export`, { kind: 'dxf', layout: 'Model', notes: [], includeAudit: false })).text()
/** What a DXF says about each dimension: how far to which side its line is, its two witness points and its size. */
function dimensionsIn(dxf: string) {
  const pairs = dxf.split(/\r?\n/)
  const found: Map<string, number>[] = []
  let current: Map<string, number> | undefined
  for (let i = 0; i + 1 < pairs.length; i += 2) {
    const [code, value] = [pairs[i]!.trim(), pairs[i + 1]!.trim()]
    if (code === '0') {
      current = value === 'DIMENSION' ? new Map() : undefined
      if (current) found.push(current)
    } else if (['10', '20', '13', '23', '14', '24', '42', '50'].includes(code)) current?.set(code, Number(value))
  }
  const round = (value: number) => Number(value.toFixed(6))
  return found.map((codes) => {
    const at = (code: string) => codes.get(code) ?? 0
    // A linear dimension has its own direction, and an aligned one goes along its two points.
    const angle = codes.has('50') ? (at('50') * Math.PI) / 180 : Math.atan2(at('24') - at('23'), at('14') - at('13'))
    const offset = Math.cos(angle) * (at('20') - at('23')) - Math.sin(angle) * (at('10') - at('13'))
    return { offset: round(offset), size: round(at('42')), from: [round(at('13')), round(at('23'))], to: [round(at('14')), round(at('24'))] }
  })
}

test('the example in the tool text draws a room with the real CLI', { timeout: 60_000 }, async () => {
  const { draw, keep } = await drawer()
  const { said, draft } = await draw(EXAMPLE)
  assert.ok(draft?.type === 'draft', said)
  assert.equal((JSON.parse(said) as { notDrawn?: number }).notDrawn, undefined, said)
  const kept = await keep(draft)
  const { entities } = await get<{ entities: Entity[] }>(`/docs/${kept.id}/at?layout=Model&bbox=-2000,-2000,6000,5000&many=1`)
  assert.deepEqual([...new Set(entities.map(({ etype }) => etype))].sort(), ['ARC', 'DIMENSION', 'HATCH', 'LWPOLYLINE', 'TEXT'])
  assert.equal(entities.find(({ etype }) => etype === 'DIMENSION')!.text, '4000')
})

test('a dimension of the AI is as big and on the same side as the CLI draws it', { timeout: 60_000 }, async () => {
  const code = `for (const offset of [600, -600]) {
  d.linearDim([0, 0], [4000, 1000], { axis: 'x', offset })
  d.linearDim([0, 0], [4000, 1000], { axis: 'y', offset })
  d.alignedDim([0, 0], [4000, 3000], { offset })
  d.alignedDim([4000, 3000], [0, 0], { offset })
  d.linearDim([0, 0], [4000, 0], { offset })
}
d.linearDim([0, 0], [4000, 1000], { axis: 'x', dim_line_point: [700, 2500] })
d.alignedDim([0, 0], [4000, 3000], { dim_line_point: [-900, 1200] })
d.linearDim([0, 0], [4000, 1000], { axis: 'y' })`
  const { draw, keep } = await drawer()
  const { said, draft } = await draw(code)
  assert.ok(draft?.type === 'draft' && draft.steps === 13, said)
  const ours = dimensionsIn(await dxfOf((await keep(draft)).id))
  // The same script, saved by the CLI itself.
  const file = path.join(temp, 'own.dxf')
  await runCli(['eval', `--workspace=${temp}`, '--code', `const d = new cad.Drawing({ units: 'mm' }); ${code}\nreturn d.save(${JSON.stringify(path.basename(file))}).ok`])
  assert.deepEqual(ours, dimensionsIn(readFileSync(file, 'utf8')))
})

test('a script that does not end, makes too much or fails draws nothing, and the AI hears why', { timeout: 90_000 }, async () => {
  const { doc, draw } = await drawer()
  const original = await dxfOf(doc.id)
  const why = async (code: string) => {
    const { said, isError, draft } = await draw(code)
    assert.ok(isError && !draft, said)
    return said
  }
  assert.match(await why('while (true) {}'), /Instruction budget exceeded[^]*Nothing of this script was drawn/)
  assert.match(await why('for (let i = 0; i < 2100; i++) d.line(0, i, 1, i)'), /2048 objects or more, and one script can give at most 2047/)
  assert.match(await why("d.line(0, 0, 100, 0)\nd.autoLayoutLabels([{ id: 'a', anchor: [0, 0], width: 4, height: 2 }])"), /autoLayoutLabels\(\) cannot be used here[^]*Nothing of this script was drawn/)
  assert.match(await why('d.line(0, 0, 100, 0)\nd.line(0, 0, nope, 0)'), /unknown variable nope[^]*Line 2:/)
  assert.match((await draw("d.line(0, 0, 100, 0, { layer: 'No such layer' })")).said, /There is no layer/)
  assert.equal(await dxfOf(doc.id), original)
})

test('a script that writes over the drawing or calls prototype autoLayoutLabels is refused, and loops with d.save draw what they should', { timeout: 60_000 }, async () => {
  const { doc, draw, keep } = await drawer()
  const original = await dxfOf(doc.id)
  const spec = JSON.stringify({ units: 'mm', entities: [{ type: 'line', start: [0, 0], end: [1, 1], layer: '0' }] })
  for (const [code, want] of [
    [`cad.create(${spec}, "extra.dxf")`, /File-writing CAD APIs cannot be used in draw scripts[^]*Nothing of this script was drawn/],
    ['cad.annotate("extra.dxf", doc.path, [{ x: 1, y: 1, message: "x" }])', /File-writing CAD APIs cannot be used in draw scripts[^]*Nothing of this script was drawn/],
    ['Object.getPrototypeOf(d).autoLayoutLabels.call(d, [])', /autoLayoutLabels\(\) cannot be used here[^]*Nothing of this script was drawn/],
    ['globalThis.require("__cad_native")', /File-writing CAD APIs cannot be used in draw scripts[^]*Nothing of this script was drawn/],
  ] as const) {
    const res = await draw(code)
    assert.ok(res.isError && !res.draft, res.said)
    assert.match(res.said, want)
  }
  assert.equal(await dxfOf(doc.id), original)
  const { draft, said } = await draw('for (let i = 0; i < 100; i++) d.rect(i * 500, 0, 400, 400); return d.save(doc.path)')
  assert.ok(draft?.type === 'draft' && draft.steps === 100, said)
  assert.equal(await dxfOf(doc.id), original)
  const started = Date.now()
  const kept = await keep(draft)
  console.log(`Keep of 100 objects: ${Date.now() - started} ms`)
  assert.equal((await get<Drawing>(`/docs/${kept.id}/drawing?layout=Model`)).elements, 100)
})

test('what the AI draws is only in the drawing after Keep, and the CLI draws all of it', { timeout: 60_000 }, async () => {
  const doc = await open('architectural_example-imperial.dwg')
  const chat = randomUUID()
  const code = `const wall = { layer: 'Wall' }
d.line(1008, 212, 1140, 212, wall)
d.polyline([[1008, 212], [1008, 320], [1140, 320]], wall)
d.arc(1056, 212, 36, 0, 90, { layer: 'Doors' })
d.circle(1100, 260, 6)
d.text(1074, 280, 'BATH', { height: 6, justify: 'MC' })
d.linearDim([1008, 320], [1140, 320], { axis: 'x', offset: 30 })
d.hatch([[1010, 214], [1020, 214], [1020, 224]], { pattern: 'SOLID' })
d.line(0, 0, 1, 1, { layer: 'No such layer' })`
  const text = await (await post(`/docs/${doc.id}/ask`, {
    chat, turn: randomUUID(), after: [], layout: 'Model', selected: [], service: 'Anthropic', draws: true, question: scriptQuestion('Room', code),
  })).text()
  const events = eventsIn(text)
  const draft = events.find((event) => event.type === 'draft')
  assert.ok(draft?.type === 'draft' && draft.steps === 7, text)
  const bytes = async (id: string) => Buffer.from(await (await post(`/docs/${id}/export`, { kind: 'drawing', layout: 'Model', notes: [], includeAudit: false })).arrayBuffer())
  const original = readFileSync(path.join(root, '../tests/fixtures/public_dwgs/architectural_example-imperial.dwg'))
  assert.ok((await bytes(doc.id)).equals(original), 'the drawing is the same, byte for byte, before Keep')
  const { doc: kept, steps: numbers } = (await (await post(`/chats/${chat}/drafts/${draft.draft}`, { doc: doc.id, last: 7 })).json()) as DraftResult
  assert.deepEqual(numbers, [1, 2, 3, 4, 5, 6, 7])
  assert.ok((await bytes(doc.id)).equals(original), 'the version before it is still the original')
  const { entities } = await get<{ entities: Entity[] }>(`/docs/${kept!.id}/at?layout=Model&bbox=1000,200,1200,400&many=1`)
  // The text of the style in use is an eighth of an inch high, so the dimension brings one of its own. The drawing has no
  // text, so the new style is a round 1% of the diagonal of the sheet, the same height `look` gives the AI. The sheet is only
  // what plots: the dimensional constraints around the plan never frame it (#1329, #1348), so it is 480 x 615 and no longer
  // 1096 x 771, and the height is 8 and not 10. Both come from the real CLI here, so the style is never written down twice.
  const properties = await get<Properties>(`/docs/${doc.id}/properties`)
  const { inspect: sheet } = await get<{ inspect: Json & { texts?: unknown[]; bbox: { width: number; height: number } } }>(`/docs/${doc.id}/inspect?layout=Model`)
  assert.deepEqual([sheet.texts?.length ?? 0, Math.round(sheet.bbox.width), Math.round(sheet.bbox.height)], [0, 480, 615])
  const height = textHeightIn(sheet, false, properties)
  assert.equal(height, 8)
  const stylesOf = async (id: string) => (await get<Properties>(`/docs/${id}/properties`)).dimStyles
  const byName = (a: { name: string }, b: { name: string }) => a.name.localeCompare(b.name)
  assert.deepEqual((await stylesOf(kept!.id)).toSorted(byName), [...properties.dimStyles, { name: `DIM_${height}`, height, decimals: 0, comma: false, isLevel: true }].toSorted(byName))
  assert.equal(entities.find(({ etype }) => etype === 'DIMENSION')?.text, '132')
  assert.deepEqual(entities.map(({ etype }) => etype).sort(), ['ARC', 'CIRCLE', 'DIMENSION', 'HATCH', 'LINE', 'LWPOLYLINE', 'TEXT'])
  assert.deepEqual(entities.filter(({ layer }) => layer === 'Wall').map(({ etype }) => etype).sort(), ['LINE', 'LWPOLYLINE'])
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

test('the AI can draw on a new drawing, with sizes that can be read, and Keep and saving work', { timeout: 60_000 }, async () => {
  const doc = (await (await post('/docs/new?units=mm')).json()) as Doc
  const chat = randomUUID()
  const say = async (question: string, after: string[] = []) => {
    const turn = randomUUID()
    const text = await (await post(`/docs/${doc.id}/ask`, { chat, turn, after, layout: 'Model', selected: [], service: 'Anthropic', draws: true, question })).text()
    return { turn, text, events: eventsIn(text) }
  }
  const seen = await say('USE look `{}`')
  const told = readFileSync(aiLog, 'utf8').trim().split('\n').map((entry) => JSON.parse(entry) as { tool?: string; result: { content: { text: string }[] } })
  const look = JSON.parse(told.findLast(({ tool }) => tool)!.result.content[0]!.text) as { blankSheet: object; textHeight: number; emptyLayers: string[] }
  assert.deepEqual([look.blankSheet, look.textHeight], [{ area: [0, 0, 20_000, 12_000] }, 250], seen.text)
  assert.ok(look.emptyLayers.includes('Furniture'))
  const code = `d.line(5000, 3000, 9000, 3000, { layer: 'Wall' })
d.hatch([[5000, 3000], [9000, 3000], [9000, 5000], [5000, 5000]], { layer: 'Door', pattern: 'SOLID' })
d.linearDim([5000, 3000], [9000, 3000], { layer: 'Dimension', axis: 'x', offset: -1000 })`
  const { events, text } = await say(scriptQuestion('Wall', code), [seen.turn])
  const draft = events.find((event) => event.type === 'draft')
  assert.ok(draft?.type === 'draft' && draft.steps === 3, text)
  const { doc: kept } = (await (await post(`/chats/${chat}/drafts/${draft.draft}`, { doc: doc.id, last: 3 })).json()) as DraftResult
  const { dimStyles } = await get<Properties>(`/docs/${kept!.id}/properties`)
  assert.deepEqual(dimStyles.map(({ name, height }) => [name, height]), [['Standard', 250]], 'the style of the new drawing is good enough')
  const { entities } = await get<{ entities: Entity[] }>(`/docs/${kept!.id}/at?layout=Model&bbox=0,0,20000,12000&many=1`)
  assert.deepEqual(entities.map(({ etype }) => etype).sort(), ['DIMENSION', 'HATCH', 'LINE'])
  assert.equal(entities.find(({ etype }) => etype === 'DIMENSION')!.text, '4000')
  const rendered = await get<Drawing>(`/docs/${kept!.id}/drawing?layout=Model&theme=light`)
  if (rendered.canOrder !== false) {
    // Draft hatches are ordered behind lines, so the hatch layer group appears before Wall in the SVG.
    assert.ok(rendered.svg.indexOf('data-layer="Door"') < rendered.svg.indexOf('data-layer="Wall"'), 'draft hatch rendered behind line')
  }
  const dxf = await (await post(`/docs/${kept!.id}/export`, { kind: 'dxf', layout: 'Model', notes: [], includeAudit: false })).text()
  assert.ok(dxf.includes('AcDbLine'))
})

test('the AI can draw on canteen.dwg and Keep produces a new version with the drawn object', { timeout: 90_000 }, async () => {
  const doc = await open('canteen.dwg')
  const chat = randomUUID()
  const text = await (await post(`/docs/${doc.id}/ask`, {
    chat, turn: randomUUID(), after: [], layout: 'Model', selected: [], service: 'Anthropic', draws: true, question: scriptQuestion('Reference line', 'd.line(0, 0, 1000, 0)'),
  })).text()
  const events = eventsIn(text)
  const draft = events.find((event) => event.type === 'draft')
  assert.ok(draft?.type === 'draft' && draft.steps === 1, text)
  const { doc: kept, steps: numbers } = (await (await post(`/chats/${chat}/drafts/${draft.draft}`, { doc: doc.id, last: 1 })).json()) as DraftResult
  assert.deepEqual(numbers, [1])
  assert.notEqual(kept!.id, doc.id)
  const { entities } = await get<{ entities: Entity[] }>(`/docs/${kept!.id}/at?layout=Model&bbox=-10,-10,1010,10&many=1`)
  assert.ok(entities.some(({ etype, length }) => etype === 'LINE' && Math.abs(length - 1000) < 1e-3))
})

test('a new drawing is an empty sheet that can be drawn on, emptied again and saved', { timeout: 90_000 }, async () => {
  await Promise.all([['mm', 'Millimeters', [0, 0, 20_000, 12_000], 250], ['in', 'Inches', [0, 0, 720, 480], 9]].map(async ([units, name, box, height]) => {
    const doc = (await (await post(`/docs/new?units=${units}`)).json()) as Doc
    assert.equal(doc.name, 'Drawing1.dwg')
    const about = <T>(id: string, what: string) => get<T>(`/docs/${id}/${what}?layout=Model`)
    // Nothing asks for the empty sheet in a special way, so every panel has to work with it.
    const [picture, measure, table, { dimStyle, dimStyles }] = await Promise.all([
      about<Drawing>(doc.id, 'drawing'), about<{ units: { name: string }; total_visible_entities: number }>(doc.id, 'measure'),
      about<LayerInfo[]>(doc.id, 'layer-table'), about<Properties>(doc.id, 'properties'),
      ...['inspect', 'layers', 'rooms', 'audit', 'snap'].map((what) => about(doc.id, what)),
    ])
    assert.equal(picture.unseen, undefined)
    assert.deepEqual([picture.bbox, picture.elements, measure.units.name, measure.total_visible_entities], [box, 0, name, 0])
    assert.deepEqual(table.map((layer) => layer.name), ['0', 'Dimension', 'Door', 'Furniture', 'Text', 'Wall', 'Window'])
    assert.equal(dimStyles.find((style) => style.name === dimStyle)?.height, height)

    const drawn = ((await (await post(`/docs/${doc.id}/edit`, { action: { op: 'add', layer: 'Wall', shapes: [line] }, targets: [] })).json()) as EditResult).doc
    assert.equal((await about<Drawing>(drawn.id, 'drawing')).elements, 1)
    // The number of an upright size runs up along its line, as on the plan of an architect.
    const upright = { type: 'dimension', mode: 'linear', axis: 'y', from: [0, 0], to: [0, 4000], dim_line_point: [-600, 4000], text_middle_point: [-850, 2000], style: dimStyle }
    const sized = ((await (await post(`/docs/${doc.id}/edit`, { action: { op: 'add', layer: 'Dimension', shapes: [upright] }, targets: [] })).json()) as EditResult).doc
    const number = (await (await post(`/docs/${sized.id}/export`, { kind: 'dxf', layout: 'Model', notes: [], includeAudit: false })).text()).split(/\r?\n/)
    const direction = number.slice(number.indexOf('AcDbMText'))
    assert.deepEqual(['11', '21'].map((code) => Math.round(Number(direction[direction.findIndex((one, i) => i % 2 === 1 && one.trim() === code) + 1]))), [0, 1])
    const { entities } = await get<{ entities: Entity[] }>(`/docs/${drawn.id}/at?layout=Model&bbox=9,9,61,11`)
    const targets = entities.map(({ handle_hex, etype }) => ({ handle_hex, etype }))
    const emptied = ((await (await post(`/docs/${drawn.id}/edit`, { action: { op: 'delete' }, targets })).json()) as EditResult).doc
    assert.deepEqual((await about<Drawing>(emptied.id, 'drawing')).bbox, box)

    const save = async (kind: string) => post(`/docs/${drawn.id}/export`, { kind, layout: 'Model', notes: [], includeAudit: false })
    const [dwg, dxf] = await Promise.all([save('drawing'), save('dxf')])
    assert.match(dwg.headers.get('content-disposition')!, /Drawing1\.dwg/)
    const text = await dxf.text()
    assert.ok(text.includes('AcDbLine') && !text.includes('AI_REVIEW_NOTES'))
  }))
  await assert.rejects(post('/docs/new?units=km'), /BAD_REQUEST/)
})

test('a Model with objects that nobody can see is not taken for an empty one', { timeout: 60_000 }, async () => {
  const dxf = (off: boolean) => ['0', 'SECTION', '2', 'HEADER', '9', '$ACADVER', '1', 'AC1015', '9', '$MEASUREMENT', '70', '0', '0', 'ENDSEC', '0', 'SECTION', '2', 'TABLES', '0', 'TABLE', '2', 'LAYER',
    '0', 'LAYER', '2', 'Wall', '70', '0', '62', off ? '-7' : '7', '6', 'CONTINUOUS', '0', 'ENDTAB', '0', 'ENDSEC', '0', 'SECTION', '2', 'ENTITIES',
    '0', 'LINE', '5', '1F', '8', 'Wall', '10', '0', '20', '0', '11', '50', '21', '10', '0', 'ENDSEC', '0', 'EOF', ''].join('\n')
  const [hidden, shown] = await Promise.all([true, false].map(async (off) => {
    const doc = (await (await ask('/docs?name=plan.dxf', { method: 'POST', body: dxf(off) })).json()) as Doc
    const { inchPatterns } = await get<Properties>(`/docs/${doc.id}/properties?layout=Model`)
    assert.equal(inchPatterns, true)
    if (off) {
      await (await post(`/docs/${doc.id}/ask`, { chat: randomUUID(), turn: randomUUID(), after: [], layout: 'Model', selected: [], service: 'Anthropic', question: 'USE look `{}`' })).text()
      const told = readFileSync(aiLog, 'utf8').trim().split('\n').map((entry) => JSON.parse(entry) as { tool?: string; result: { content: { text: string }[] } })
      const look = JSON.parse(told.findLast(({ tool }) => tool)!.result.content[0]!.text) as object
      assert.ok('unseen' in look && !('blankSheet' in look), JSON.stringify(look))
    }
    return get<Drawing>(`/docs/${doc.id}/drawing?layout=Model`)
  }))
  assert.deepEqual([hidden!.elements, hidden!.unseen, shown!.unseen], [0, true, undefined])
})

test('every drawing is deleted when the program is stopped', { timeout: 20_000, skip: process.platform === 'win32' && 'Windows has no SIGTERM' }, async () => {
  assert.ok(readdirSync(temp).some((name) => name.startsWith('maiyulao-web-')))
  // Several commands are in the middle of their work, and would write into the folder again.
  const { id } = await open('canteen.dwg')
  const busy = ['pdf', 'svg', 'notes-dwg', 'notes-dxf'].map((kind) => post(`/docs/${id}/export`, { kind, layout: 'Model' }).catch(() => {}))
  const answer = await post(`/docs/${id}/ask`, { chat: randomUUID(), turn: randomUUID(), after: [], question: 'FOREVER', layout: 'Model', selected: [], service: 'Anthropic' })
  await answer.body!.getReader().read()
  const log = () => readFileSync(aiLog, 'utf8').trim().split('\n').map((entry) => JSON.parse(entry) as { pid?: number; cwd?: string; purge?: string })
  const { pid, cwd: answering } = log().findLast((entry) => entry.pid)!
  // Every chat of this run is forgotten when the helper stops, not only the last one. Each purge is a program of its own
  // that goes on after the helper and writes to the log, so the folder may only be deleted once all of them are done.
  const chats = [...new Set(log().flatMap(({ cwd }) => (cwd ? [cwd] : [])))]
  // Without the folder of the chat that is still answering, an empty list would let the check below pass with nothing to wait for.
  assert.ok(answering && chats.includes(answering), `no folder of the open chat in the log: ${JSON.stringify(chats)}`)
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
  const unpurged = () => {
    const purges = new Set(log().map(({ purge }) => purge))
    return chats.filter((cwd) => !purges.has(cwd))
  }
  const purged = () => unpurged().length === 0
  for (let i = 0; i < 50 && !(gone() && purged()); i++) await new Promise((resolve) => setTimeout(resolve, 50))
  assert.ok(gone(), 'AI helper still running after shutdown')
  assert.deepEqual(unpurged(), [], 'chat purge missing after shutdown')
})
