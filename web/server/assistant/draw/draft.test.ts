import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, afterEach, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { ChatEvent, DraftResult } from '../../../shared/chat.ts'
import type { Json } from '../../cli/run.ts'
import type { Person } from '../tools.ts'

const temp = mkdtempSync(path.join(tmpdir(), 'draft-test-'))
const LOG = path.join(temp, 'log')
const standIn = (name: string) => fileURLToPath(new URL(`../testing/${name}.mjs`, import.meta.url))
Object.assign(process.env, {
  STAND_IN_LOG: LOG, MAIYULAO_CLAUDE_BIN: standIn('claude'), MAIYULAO_AGY_BIN: path.join(temp, 'no-agy'), MAIYULAO_CAD_BIN: standIn('cad'), CLAUDE_CONFIG_DIR: temp, MAIYULAO_WEB_SETTINGS: path.join(temp, 'web.json'),
})
// Read only now, because they look at the names above when they start.
const { app } = await import('../../app.ts')
const { closeChats } = await import('../chats.ts')
const { drawingFor, failure, scriptFor } = await import('./tool.ts')
const { addUpload, cleanUp, getDoc } = await import('../../documents/store.ts')
after(async () => {
  // Programs that end or tidy up can still write into the folder for a moment, so it goes only after them.
  await closeChats()
  cleanUp()
  rmSync(temp, { recursive: true, force: true })
})

const PLAN = '0\nEOF\n'
const from = { incoming: { socket: { remoteAddress: '127.0.0.1' } } }
const headers = { host: 'localhost:5173', 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' }
const request = (url: string, init: RequestInit = {}) => app.request(`http://localhost:5173/api${url}`, { headers, ...init }, from)
const used: string[] = []
afterEach(async () => {
  delete process.env.STAND_IN_DRAW_MS
  delete process.env.STAND_IN_EDIT_MS
  delete process.env.STAND_IN_TEXT
  delete process.env.STAND_IN_EDIT_FAILS
  delete process.env.STAND_IN_LOSSY
  delete process.env.STAND_IN_CHECK_STRICT
  delete process.env.STAND_IN_DEGRADED
  delete process.env.STAND_IN_REFUSE_ORDER
  delete process.env.STAND_IN_NO_SPEC
  await Promise.all(used.splice(0).map((chat) => request(`/chats/${chat}`, { method: 'DELETE' })))
})

const line = (y: number, more: Json = {}) => ({ type: 'line', layer: 'Wall', from: [0, y], to: [5, y], ...more })
const refused = { type: 'text', layer: 'Wall', at: [0, 0], value: 'REFUSED', height: 5 }
/** A script that draws these objects, written as a spec has them. */
const scriptOf = (steps: unknown[]) => `${JSON.stringify(steps)}.forEach((one) => d.raw(one))`
const inputOf = (title: string, ...steps: unknown[]) => ({ title, code: scriptOf(steps) })
const script = (code: string) => `USE draw \`${JSON.stringify({ title: 'Some lines', code })}\``
const draw = (...steps: unknown[]) => script(scriptOf(steps))
/** One script for each `per` objects. */
const scripts = (per: number, steps: unknown[]) => Array.from({ length: Math.ceil(steps.length / per) }, (_, i) => draw(...steps.slice(i * per, (i + 1) * per))).join(' ')
const lines = (count: number) => Array.from({ length: count }, (_, y) => line(y))
/** For the tool by itself, without a CAD program: what the next scripts draw. So many objects would not fit in a script. */
let next: unknown[] = []
const runScript = async (): Promise<Json> => ({ ok: true, result: { entities: next } })
type Events = ChatEvent[]
const eventsOf = (text: string): Events => text.trim().split('\n').filter(Boolean).map((one) => JSON.parse(one) as ChatEvent)

async function open() {
  const doc = await addUpload('plan.dxf', 6, (async function* () { yield Buffer.from(PLAN) })())
  const chat = randomUUID()
  const copies = () => readdirSync(path.dirname(doc.dir)).filter((name) => readdirSync(path.join(path.dirname(doc.dir), name)).some((file) => file.startsWith('drawing.')))
  const before = copies()
  used.push(chat)
  const turns: string[] = []
  const send = (question: string, more: Json = {}) => {
    const turn = randomUUID()
    const body = JSON.stringify({ chat, turn, after: [...turns], question, layout: 'Model', selected: [], service: 'Anthropic', draws: true, ...more })
    turns.push(turn)
    return request(`/docs/${doc.id}/ask`, { method: 'POST', body })
  }
  const keep = (draft: string, of = doc.id, last = 1000) => request(`/chats/${chat}/drafts/${draft}`, { method: 'POST', body: JSON.stringify({ doc: of, last }) })
  return {
    doc, chat, send, keep,
    ask: async (question: string, more?: Json) => eventsOf(await (await send(question, more)).text()),
    undo: (draft: string) => request(`/chats/${chat}/drafts/${draft}`, { method: 'DELETE' }),
    /** Every other copy of the drawing on this computer. */
    others: () => copies().filter((name) => !before.includes(name)),
  }
}
const drawnIn = (events: Events) => events.flatMap((event) => (event.type === 'draw' ? event.steps : []))
const draftIn = (events: Events) => {
  const found = events.find((event) => event.type === 'draft')
  return found?.type === 'draft' ? found.draft : assert.fail('no draft')
}
const keptIn = async (answer: Response) => {
  assert.equal(answer.status, 200, await answer.clone().text())
  const { doc, steps } = (await answer.json()) as DraftResult
  const text = readFileSync(getDoc(doc!.id).file, 'utf8')
  assert.ok(text.startsWith(PLAN))
  return { id: doc!.id, steps, added: text.slice(PLAN.length).trim().split('\n').filter(Boolean).map((one) => JSON.parse(one) as Json) }
}
const codeOf = async (answer: Response) => ((await answer.json()) as { code?: string }).code
const lastResult = () => {
  const logged = readFileSync(LOG, 'utf8').trim().split('\n').map((one) => JSON.parse(one) as Json)
  const { result } = logged.findLast((entry) => entry.tool === 'draw') as { result: { content: { text: string }[]; isError?: boolean } }
  return result
}
/** Reads until this many steps were drawn, and then the page leaves, as with Stop. */
async function stopAfter(answer: Response, count: number) {
  const reader = answer.body!.getReader()
  let text = ''
  for (;;) {
    const { done, value } = await reader.read()
    assert.ok(!done, 'the answer ended too early')
    text += new TextDecoder().decode(value)
    const events = eventsOf(text.slice(0, text.lastIndexOf('\n') + 1))
    if (drawnIn(events).length < count) continue
    await reader.cancel()
    const first = events.find((event) => event.type === 'draw')
    return { draft: first?.type === 'draw' ? first.draft : '', last: drawnIn(events).at(-1)!.n }
  }
}

test('each script shows its objects at once and in order, and nothing is in the drawing before Keep', async () => {
  const { doc, ask, keep, others } = await open()
  const events = await ask(scripts(4, lines(8)))
  assert.deepEqual(events.flatMap((event) => (event.type === 'draw' ? [event.steps.length] : [])), [4, 4])
  assert.deepEqual(drawnIn(events).map(({ n }) => n), [1, 2, 3, 4, 5, 6, 7, 8])
  // The person sees what is being drawn before the first step.
  const kinds = events.map(({ type }) => type)
  assert.ok(kinds.indexOf('step') < kinds.indexOf('draw') && kinds.lastIndexOf('draw') < kinds.lastIndexOf('step-end') && kinds.indexOf('draft') < kinds.indexOf('end'))
  assert.deepEqual(events.find(({ type }) => type === 'step'), { type: 'step', step: { id: 1, tool: 'draw', title: 'Some lines' } })
  assert.equal(readFileSync(doc.file, 'utf8'), PLAN)
  const kept = await keptIn(await keep(draftIn(events)))
  assert.deepEqual(kept.added.map(({ op, layer, from: at }) => [op, layer, at]), Array.from({ length: 8 }, (_, y) => ['add', 'Wall', [0, y]]))
  assert.equal(readFileSync(doc.file, 'utf8'), PLAN)
  assert.deepEqual(others(), [kept.id])
  // The first answer may not have arrived, so a second Keep gives the same version, as long as it is there.
  assert.equal((await keptIn(await keep(draftIn(events)))).id, kept.id)
  assert.deepEqual(others(), [kept.id])
  await request(`/docs/${kept.id}`, { method: 'DELETE' })
  assert.equal(await codeOf(await keep(draftIn(events))), 'DRAFT_GONE')
})

test('Undo, a new question and the end of the chat all leave nothing', async () => {
  const { doc, chat, ask, undo, keep, others } = await open()
  const first = draftIn(await ask(draw(line(1))))
  assert.equal(others().length, 1)
  assert.equal((await undo(first)).status, 200)
  assert.deepEqual([others(), await codeOf(await keep(first))], [[], 'DRAFT_GONE'])
  const second = draftIn(await ask(draw(line(2))))
  const third = draftIn(await ask(draw(line(3))))
  assert.equal(await codeOf(await keep(second)), 'DRAFT_GONE')
  assert.equal(others().length, 1)
  await request(`/chats/${chat}`, { method: 'DELETE' })
  assert.deepEqual([others(), await codeOf(await keep(third))], [[], 'DRAFT_GONE'])
  assert.equal(readFileSync(doc.file, 'utf8'), PLAN)
})

test('after a stop, Keep takes what the person saw and nothing more', async () => {
  process.env.STAND_IN_DRAW_MS = '25'
  const { send, keep, others } = await open()
  const { draft, last } = await stopAfter(await send(scripts(5, lines(20))), 5)
  // At once, while the answer may still be ending.
  const kept = await keptIn(await keep(draft, undefined, last))
  assert.equal(kept.added.length, last)
  assert.deepEqual(kept.steps, Array.from({ length: last }, (_, i) => i + 1))
  assert.deepEqual(others(), [kept.id])
})

test('a step that is in the file already, but not on the page yet, comes out again', async () => {
  const { ask, keep, others } = await open()
  const draft = draftIn(await ask(draw(line(1), line(2), line(3))))
  const kept = await keptIn(await keep(draft, undefined, 2))
  assert.deepEqual([kept.steps, kept.added.length], [[1, 2], 2])
  assert.deepEqual(others(), [kept.id])
  const again = draftIn(await ask(draw(line(1))))
  assert.equal(await codeOf(await keep(again, undefined, 0)), 'DRAFT_EMPTY')
})

test('a refused step is named, and the rest stays', async () => {
  const { ask, keep } = await open()
  const events = await ask(draw(line(1), refused, line(2), line(3, { layer: 'Nope' }), line(4)))
  assert.deepEqual(drawnIn(events).map(({ n }) => n), [1, 2, 3, 4])
  const gone = events.find(({ type }) => type === 'draw-gone')
  assert.ok(gone?.type === 'draw-gone' && gone.problem?.code === 'INVALID_ARGS')
  assert.deepEqual(gone.steps, [2])
  assert.deepEqual(events.find(({ type }) => type === 'step-end'), {
    type: 'step-end', id: 1, failed: false, drawn: { steps: 3, refused: 2, names: [{ type: 'line', layer: 'Nope' }, { type: 'text', layer: 'Wall' }] },
  })
  assert.match(lastResult().content[0]!.text, /There is no layer \\"Nope\\".*this text is refused/)
  const kept = await keptIn(await keep(draftIn(events)))
  assert.deepEqual([kept.steps, kept.added.length], [[1, 3, 4], 3])
})

test('a dimension that nobody could read brings its own style, once, and also when the file is made again', async () => {
  process.env.STAND_IN_TEXT = '3000'
  process.env.STAND_IN_DRAW_MS = '15'
  const { send, keep } = await open()
  const size = (y: number) => ({ type: 'dimension', layer: 'Wall', from: [0, y], to: [4000, y], mode: 'linear', axis: 'x', offset: -600 })
  const { draft, last } = await stopAfter(await send(scripts(3, Array.from({ length: 12 }, (_, y) => size(y)))), 3)
  const { added } = await keptIn(await keep(draft, undefined, last))
  assert.deepEqual(added.filter((one) => 'new_style' in one), [{ new_style: { name: 'DIM_3000', text_height: 3000, decimals: 0 } }])
  assert.deepEqual([...new Set(added.flatMap(({ style }) => (style ? [style] : [])))], ['DIM_3000'])
})

test('a refusal without a name costs only the step that it is about', async () => {
  const { ask, keep } = await open()
  const events = await ask(draw(line(1), line(2), { ...refused, value: 'BROKEN' }, line(3), line(4)))
  const { added } = await keptIn(await keep(draftIn(events)))
  assert.deepEqual(added.map(({ from: at }) => (at as number[])[1]), [1, 2, 3, 4])
})

test('a problem that is not about the steps loses none of them, and Keep works later', async () => {
  process.env.STAND_IN_EDIT_FAILS = '1'
  const { ask, keep } = await open()
  const draft = draftIn(await ask(draw(line(1), line(2))))
  assert.equal((await keep(draft)).ok, false)
  delete process.env.STAND_IN_EDIT_FAILS
  assert.equal((await keptIn(await keep(draft))).added.length, 2)
})

test('a file that the CLI never changes is found out at once, and not step by step', async () => {
  process.env.STAND_IN_LOSSY = '1'
  const { ask, others } = await open()
  const runs = () => readFileSync(LOG, 'utf8').split('\n').filter((one) => one.startsWith('{"lossy"')).length
  const before = runs()
  const events = await ask(draw(...lines(40)))
  assert.equal(runs() - before, 1)
  assert.ok(!events.some(({ type }) => type === 'draft'))
  const gone = events.find(({ type }) => type === 'draw-gone')
  assert.ok(gone?.type === 'draw-gone' && gone.problem?.code === 'EDIT_FILE' && gone.steps.length === 40)
  assert.match(lastResult().content[0]!.text, /cannot be changed at all/)
  assert.deepEqual(others(), [])
})

test('many steps that the CLI refuses without a name do not keep the person waiting', async () => {
  const { ask } = await open()
  const started = Date.now()
  const events = await ask(draw(...Array.from({ length: 60 }, () => ({ ...refused, value: 'BROKEN' }))))
  assert.ok(!events.some(({ type }) => type === 'draft'))
  const gone = events.flatMap((event) => (event.type === 'draw-gone' ? event.steps : []))
  assert.equal(new Set(gone).size, 60)
  assert.ok(events.filter(({ type }) => type === 'draw-gone').length < 40, `${Date.now() - started} ms`)
  // Those that were never tried alone may be right, and the AI must not take them for wrong.
  assert.match(lastResult().content[0]!.text, /not tried alone and may be right\. Draw it again if it is still needed/)
})

test('after a problem that is not about the steps, the AI hears that they are in the draft', async () => {
  process.env.STAND_IN_EDIT_FAILS = '1'
  const { ask } = await open()
  await ask(draw(line(1), line(2)))
  assert.equal(lastResult().isError, true)
  assert.match(lastResult().content[0]!.text, /2 objects are in the draft.*Do not draw them again/)
})

const toolAlone = async (begins: [string | undefined, boolean?][], events: ChatEvent[] = [], allowMore: Person['allowMore'] = async () => false) => {
  const { doc } = await open()
  const begin = ({ title }: { title?: string }) => {
    const one: [string | undefined, boolean?] = [title]
    begins.push(one)
    return (failed: boolean) => void (one[1] = failed)
  }
  return drawingFor(doc, 'Model', begin, (event) => events.push(event), runScript, allowMore, new AbortController().signal)
}

test('the title is there before the script, and an input that was cut off ends without drawing', async () => {
  const begins: [string | undefined, boolean?][] = []
  const events: ChatEvent[] = []
  const { tool, onPiece, end } = await toolAlone(begins, events)
  const steps = [line(1), line(2), line(3)]
  const input = inputOf('Lines', ...steps)
  const text = JSON.stringify(input)
  onPiece('cut', text.slice(0, 20))
  assert.deepEqual([begins, drawnIn(events)], [[['Lines']], []])
  onPiece('again', text)
  next = steps
  assert.deepEqual(begins, [['Lines', true], ['Lines']])
  await tool.run(input, new AbortController().signal)
  assert.deepEqual(begins, [['Lines', true], ['Lines', false]])
  assert.equal(end()?.size, 3)
  await end()?.discard()
})

test('nothing but refused steps is no draft', async () => {
  const { ask, others } = await open()
  const events = await ask(draw(refused, { type: 'script' }))
  assert.ok(!events.some(({ type }) => type === 'draft'))
  assert.deepEqual(events.find(({ type }) => type === 'step-end'), { type: 'step-end', id: 1, failed: true, drawn: { steps: 0, refused: 2, names: [{ type: 'script' }, { type: 'text', layer: 'Wall' }] } })
  assert.deepEqual(others(), [])
})

test('Claude Code dies while it writes the second script, and the first one can still be kept', async () => {
  const { ask, keep } = await open()
  const events = await ask(scripts(3, lines(6)) + ' DIES')
  const end = events.at(-1)
  assert.ok(end?.type === 'end' && end.problem?.code === 'AI_FAILED')
  assert.deepEqual(events.filter(({ type }) => type === 'step-end').map((event) => event.type === 'step-end' && event.failed), [false, true])
  assert.equal((await keptIn(await keep(draftIn(events)))).added.length, 3)
})

test('a script that does not work says why, and draws nothing', async () => {
  const { ask, others } = await open()
  const events = await ask(script('d.line(0, 0, 1, 1); nothing()'))
  assert.deepEqual([drawnIn(events), lastResult().isError], [[], true])
  assert.match(lastResult().content[0]!.text, /nothing is not defined\nLine 1:[^]*Nothing of this script was drawn/)
  await ask(script('return'))
  assert.match(lastResult().content[0]!.text, /drew nothing/)
  await ask(script("d.line(0, 0, 1, 1, { layer: 'Wall' }).fillet()"))
  assert.match(lastResult().content[0]!.text, /fillet cannot be used here, so nothing was drawn/)
  assert.deepEqual(others(), [])
})

test('a return in the script ends it, and what was drawn until then comes out', async () => {
  const { ask } = await open()
  const events = await ask(script("d.line(0, 0, 1, 1, { layer: 'Wall' }); return; d.line(0, 1, 1, 1)"))
  assert.equal(drawnIn(events).length, 1)
})

test('the AI hears what was left out or cannot be drawn', async () => {
  const { ask } = await open()
  const events = await ask(draw(line(1, { color: 1 }), { type: 'spline', layer: 'Wall' }))
  assert.equal(drawnIn(events).length, 1)
  const said = JSON.parse(lastResult().content[0]!.text) as Json
  assert.deepEqual([said.drawn, said.notDrawn], [1, 1])
  assert.match(String(said.leftOut), /color/)
})

test('a mistake that is in many large objects costs the AI only a few words', async () => {
  const { tool, end } = await toolAlone([], [])
  const points = Array.from({ length: 600 }, (_, x) => [x, x % 2])
  next = [...Array.from({ length: 30 }, () => ({ type: 'polyline', layer: 'A-WALL', points })), { type: 'line', layer: 'x'.repeat(100_000), from: [0, 0], to: [1, 1] }, line(1)]
  const said = await tool.run(inputOf('Walls'), new AbortController().signal)
  assert.ok(said.length < 3000, String(said.length))
  const { drawn, notDrawn, why } = JSON.parse(said) as { drawn: number; notDrawn: number; why: Json[] }
  assert.deepEqual([drawn, notDrawn, why.length], [1, 31, 2])
  assert.deepEqual([why[0]!.objects, why[0]!.type, why[0]!.layer], [30, 'polyline', 'A-WALL'])
  await end()?.discard()
})

test('two scripts at once are drawn one after the other, and each hears of its own objects', async () => {
  const events: ChatEvent[] = []
  const { tool, end } = await toolAlone([], events)
  const signal = new AbortController().signal
  next = lines(5)
  const first = tool.run(inputOf('First'), signal)
  const second = tool.run(inputOf('Second'), signal).then((said) => JSON.parse(said) as Json)
  assert.equal((JSON.parse(await first) as Json).drawn, 5)
  next = [refused, line(9)]
  const { drawn, notDrawn } = await second
  assert.deepEqual([drawn, notDrawn], [1, 1])
  await end()?.discard()
})

test('a CLI that cannot run drawing scripts is named to the AI', async () => {
  process.env.STAND_IN_NO_SPEC = '1'
  const { ask } = await open()
  await ask(draw(line(1)))
  assert.match(lastResult().content[0]!.text, /Tell the person to install a newer maiyulao-cad/)
})

test('Keep refuses when another version is on the page, and the draft stays', async () => {
  const { ask, keep } = await open()
  const draft = draftIn(await ask(draw(line(1))))
  assert.equal(await codeOf(await keep(draft, randomUUID())), 'DRAFT_OLD')
  assert.equal((await keptIn(await keep(draft))).added.length, 1)
})

test('two Keeps at once give one version, and a chat that ends meanwhile leaves none', async () => {
  const { ask, keep, others } = await open()
  const draft = draftIn(await ask(draw(line(1))))
  const both = await Promise.all([keep(draft), keep(draft)])
  const [one, two] = await Promise.all(both.map(keptIn))
  assert.equal(one!.id, two!.id)
  assert.equal(others().length, 1)

  process.env.STAND_IN_EDIT_MS = '250'
  const next = await open()
  const stopped = await stopAfter(await next.send(draw(...lines(12))), 3)
  const keeping = next.keep(stopped.draft)
  await new Promise((resolve) => setTimeout(resolve, 60))
  await request(`/chats/${next.chat}`, { method: 'DELETE' })
  assert.notEqual((await keeping).status, 200)
  assert.deepEqual(next.others(), [])
})

test('no more than 2000 objects, until the person says that it may go on', async () => {
  const { ask, keep } = await open()
  const events = await ask('USE draw `LINES 2003`')
  assert.equal(drawnIn(events).length, 2000)
  assert.match(lastResult().content[0]!.text, /limit of 2000 objects/)
  assert.equal((await keptIn(await keep(draftIn(events), undefined, 2000))).added.length, 2000)
})

test('at the limit, a step that the CLI refused does not count as an answer of the person', async () => {
  const asked: number[] = []
  let says = true
  const { tool, end } = await toolAlone([], [], async (drawn) => (asked.push(drawn), says))
  const run = async (steps: unknown[]) => {
    next = steps
    return JSON.parse(await tool.run(inputOf('Lines'), new AbortController().signal)) as Json
  }
  const first = await run([refused, ...lines(2002)])
  assert.deepEqual([first.drawn, 'limit' in first], [1999, true])
  const second = await run([line(1), line(2), line(3), line(4)])
  assert.deepEqual([second.drawn, 'limit' in second, asked], [4, false, [1999]])
  // A new limit is a new question, and after a no the person is not asked again.
  await run(lines(1999))
  says = false
  await assert.rejects(run([line(1)]), { code: 'DRAW_ENOUGH' })
  says = true
  await assert.rejects(run([line(1)]), { code: 'DRAW_ENOUGH' })
  assert.deepEqual(asked, [1999, 3999])
  await end()?.discard()
})

test('only the yes on the card lets the AI go on, never words or a yes for always', async () => {
  const { chat, send, keep } = await open()
  const more = async (permission: string) => {
    const events: ChatEvent[] = []
    let left = ''
    for await (const piece of (await send(`USE draw \`LINES 2003\` ${draw(line(1))}`)).body!.pipeThrough(new TextDecoderStream())) {
      const all = (left + piece).split('\n')
      left = all.pop()!
      for (const event of all.map((one) => JSON.parse(one) as ChatEvent)) {
        events.push(event)
        if (event.type !== 'request') continue
        assert.deepEqual(event.request, { id: event.request.id, kind: 'more', drawn: 2000 })
        const reply = (body: Json) => request(`/chats/${chat}/requests/${event.request.id}`, { method: 'POST', body: JSON.stringify(body) })
        for (const wrong of [{ answers: [['不要继续']] }, { answers: [['yes']] }, { permission: 'always' }]) assert.equal((await reply(wrong)).status, 422)
        assert.equal((await reply({ permission })).status, 200)
      }
    }
    return events
  }
  const no = await more('no')
  assert.equal(drawnIn(no).length, 2000)
  assert.deepEqual([lastResult().isError, /does not want more/.test(lastResult().content[0]!.text)], [true, true])
  const yes = await more('once')
  assert.equal(drawnIn(yes).length, 2001)
  assert.equal((await keptIn(await keep(draftIn(yes), undefined, 2001))).added.length, 2001)
})

test('without a page that can show a draft, the AI has no tool to draw', async () => {
  const { ask } = await open()
  const events = await ask('USE look', { draws: false })
  const { args } = readFileSync(LOG, 'utf8').trim().split('\n').map((one) => JSON.parse(one) as { args?: string[] }).findLast((entry) => entry.args)!
  assert.doesNotMatch(args!.join(' '), /__draw\b/)
  assert.equal(events.at(-1)?.type, 'end')
})

test('the same Keep gives the same version, and another one never does', async () => {
  const { ask, keep } = await open()
  const draft = draftIn(await ask(draw(...lines(3))))
  const both = await Promise.all([keep(draft, undefined, 2), keep(draft, undefined, 3)])
  assert.deepEqual(both.map(({ status }) => status === 200), [true, false])
  const kept = await keptIn(both[0]!)
  assert.deepEqual(kept.steps, [1, 2])
  assert.equal(await codeOf(await keep(draft, undefined, 3)), 'DRAFT_OLD')
  assert.equal(await codeOf(await keep(draft, randomUUID(), 2)), 'DRAFT_OLD')
  assert.equal((await keptIn(await keep(draft, undefined, 2))).id, kept.id)
})

test('a late Undo takes back a version that no page has, and never one that somebody opened', async () => {
  const lost = await open()
  const first = draftIn(await lost.ask(draw(line(1))))
  await lost.keep(first)
  assert.equal((await lost.undo(first)).status, 200)
  assert.deepEqual([lost.others(), await codeOf(await lost.keep(first))], [[], 'DRAFT_GONE'])
  const { ask, keep, undo, others } = await open()
  const second = draftIn(await ask(draw(line(1))))
  const kept = await keptIn(await keep(second))
  // The page must tell a late Undo that did nothing from one that took the version back.
  const late = await undo(second)
  assert.equal(late.status, 200)
  const { doc, steps } = (await late.json()) as DraftResult
  assert.deepEqual([doc?.id, steps], [kept.id, [1]])
  assert.deepEqual(others(), [kept.id])
})

test('a late Undo that takes the version back gives nothing', async () => {
  const { ask, keep, undo, others } = await open()
  const draft = draftIn(await ask(draw(line(1))))
  assert.equal((await keep(draft)).status, 200)
  const undone = await undo(draft)
  assert.deepEqual([undone.status, await undone.json()], [200, {}])
  assert.deepEqual(others(), [])
})

test('a script that saves hears that nothing was saved, and its objects are in the draft', async () => {
  const { ask } = await open()
  const events = await ask(script("d.line(0, 0, 5, 0, { layer: 'Wall' })\nconst { ok, saved } = d.save('x.dwg')\nif (ok || saved) throw new Error('It says that it saved.')"))
  assert.equal(drawnIn(events).length, 1)
  assert.match(lastResult().content[0]!.text, /Nothing was saved/)
  await ask(draw(line(1)))
  assert.doesNotMatch(lastResult().content[0]!.text, /Nothing was saved/)
})

test('only Model can be drawn in, and a request that makes no sense keeps nothing', async () => {
  const { chat, ask } = await open()
  const events = await ask(draw(line(1)), { layout: 'A1' })
  assert.deepEqual([drawnIn(events), lastResult().isError], [[], true])
  const draft = draftIn(await ask(draw(line(1))))
  for (const body of [{}, { doc: 'x' }, { doc: 7, last: 1 }, { doc: 'x', last: '1' }, { doc: 'x', last: 1.5 }]) {
    assert.equal(await codeOf(await request(`/chats/${chat}/drafts/${draft}`, { method: 'POST', body: JSON.stringify(body) })), 'BAD_REQUEST')
  }
  assert.equal(await codeOf(await request(`/chats/nope/drafts/${draft}`, { method: 'DELETE' })), 'BAD_REQUEST')
})

test('the next question hears what the person did with the draft', async () => {
  const { ask, undo } = await open()
  const asked = () => (readFileSync(LOG, 'utf8').trim().split('\n').map((one) => JSON.parse(one) as Json).findLast((entry) => entry.args)!.question as string)
  await undo(draftIn(await ask(draw(line(1)))))
  const blocked = (await ask('And now?', { service: 'other.example.com' })).at(-1)
  assert.ok(blocked?.type === 'end' && blocked.problem?.code === 'AI_OTHER_SERVICE')
  await ask('Thanks')
  assert.match(asked(), /undid your last draft/)
  await undo(draftIn(await ask(draw(line(1)))))
  assert.ok(!asked().includes('last draft'), 'only once')
  await ask('Hm')
  assert.match(asked(), /undid your last draft/)
})

test('a question without a decision undoes the draft, and the AI hears it only in the session that drew it', async () => {
  const { doc, chat, ask, keep } = await open()
  const asked = () => (readFileSync(LOG, 'utf8').trim().split('\n').map((one) => JSON.parse(one) as Json).findLast((entry) => entry.args)!.question as string)
  const first = draftIn(await ask(draw(line(1))))
  // The same question again: it goes on from before the drawing, so there is nothing to tell.
  const body = JSON.stringify({ chat, turn: randomUUID(), after: [], question: 'Once more', layout: 'Model', selected: [], service: 'Anthropic' })
  await (await request(`/docs/${doc.id}/ask`, { method: 'POST', body })).text()
  assert.ok(!asked().includes('last draft'))
  assert.equal(await codeOf(await keep(first)), 'DRAFT_GONE')
  const second = draftIn(await ask(draw(line(2))))
  await ask('Something else')
  assert.match(asked(), /undid your last draft/)
  assert.equal(await codeOf(await keep(second)), 'DRAFT_GONE')
  await ask('And now?')
  assert.ok(!asked().includes('last draft'), 'only once')
})

test('after Keep and then undo, the next question does not hear that the draft is in the drawing', async () => {
  const { doc, chat, ask, keep } = await open()
  const asked = () => (readFileSync(LOG, 'utf8').trim().split('\n').map((one) => JSON.parse(one) as Json).findLast((entry) => entry.args)!.question as string)
  const askAbout = async (id: string) => {
    const body = JSON.stringify({ chat, turn: randomUUID(), after: [], question: 'And now?', layout: 'Model', selected: [], service: 'Anthropic' })
    await (await request(`/docs/${id}/ask`, { method: 'POST', body })).text()
    return asked()
  }
  await keep(draftIn(await ask(draw(line(1)))))
  const old = await askAbout(doc.id)
  assert.ok(!old.includes('kept your last draft'))
  assert.match(old, /nothing of it is in the drawing/)
  const kept = await keptIn(await keep(draftIn(await ask(draw(line(1))))))
  const blocked = (await ask('And now?', { service: 'other.example.com' })).at(-1)
  assert.ok(blocked?.type === 'end' && blocked.problem?.code === 'AI_OTHER_SERVICE')
  assert.match(await askAbout(kept.id), /kept your last draft/)
})

test('a chat with a draft does not make way for a new chat', async () => {
  const { doc, ask, keep } = await open()
  const draft = draftIn(await ask(draw(line(1))))
  for (let i = 0; i < 12; i++) {
    const chat = randomUUID()
    used.push(chat)
    const body = JSON.stringify({ chat, turn: randomUUID(), after: [], question: 'Hello', layout: 'Model', selected: [], service: 'Anthropic' })
    await (await request(`/docs/${doc.id}/ask`, { method: 'POST', body })).text()
  }
  assert.equal((await keptIn(await keep(draft))).added.length, 1)
})

test('Draft.finish enforces strict mode (allow_lossy: false) and refuses degraded writes', async () => {
  process.env.STAND_IN_CHECK_STRICT = '1'
  const { ask, keep, others } = await open()
  const events = await ask(draw(line(1)))
  assert.equal((await keptIn(await keep(draftIn(events)))).added.length, 1)
  const strictEntries = readFileSync(LOG, 'utf8').trim().split('\n').map((one) => JSON.parse(one) as Json).filter((entry) => 'allow_lossy' in entry)
  assert.ok(strictEntries.length >= 1)
  assert.ok(strictEntries.every((entry) => entry.allow_lossy === false))
  assert.equal(others().length, 1)

  process.env.STAND_IN_DEGRADED = '1'
  const second = await open()
  const degraded = await second.ask(draw(line(2)))
  assert.ok(!degraded.some(({ type }) => type === 'draft'))
  const gone = degraded.find(({ type }) => type === 'draw-gone')
  assert.ok(gone?.type === 'draw-gone' && gone.problem?.code === 'EDIT_FILE')
  assert.deepEqual(second.others(), [])
})

test('draft hatches get draw_order to back, and fall back cleanly if draw_order is refused', async () => {
  const hatch = { type: 'hatch', layer: 'Wall', points: [[0, 0], [5, 0], [5, 5], [0, 5]], pattern: 'SOLID' }
  const { ask, keep } = await open()
  const events = await ask(draw(line(1), hatch))
  const kept = await keptIn(await keep(draftIn(events)))
  assert.equal(kept.added.length, 3)
  assert.equal(kept.added[1]!.id, 'fill1')
  assert.deepEqual(kept.added[2], { op: 'draw_order', refs: ['fill1'], to: 'back' })

  for (const mode of ['index', 'code'] as const) {
    process.env.STAND_IN_REFUSE_ORDER = mode
    const fallback = await open()
    const retryEvents = await fallback.ask(draw(line(1), hatch))
    const retryKept = await keptIn(await fallback.keep(draftIn(retryEvents)))
    assert.deepEqual(retryKept.steps, [1, 2], `fallback mode=${mode}`)
    assert.deepEqual(retryKept.added.map(({ op, type }) => [op, type]), [['add', 'line'], ['add', 'hatch']], `fallback mode=${mode}`)
  }
})

/** An answer of `cad_eval` that failed, as the CLI writes it. */
const failed = (error: Json) => ({ ok: false, error: JSON.stringify(error) })

test('too many objects in one script names the limit that the CLI gives, one below its chunk', () => {
  const said = failure(failed({ error_code: 'COACH_SPEC_STREAMED', message: 'toSpec() is unavailable', detail: { chunk_size: 2048 } })).message
  assert.match(said, /2048 objects or more/)
  assert.match(said, /at most 2047/)
  assert.match(said, /at most 2000 for one request/)
  // Another chunk in a newer CLI, and the words follow it.
  assert.match(failure(failed({ error_code: 'COACH_SPEC_STREAMED', message: 'x', detail: { chunk_size: 10 } })).message, /10 objects or more[^]*at most 9\b/)
})

test('a streamed spec without a usable chunk size gives the words of the CLI, and never a wrong number', () => {
  for (const detail of [undefined, {}, { chunk_size: '2048' }, { chunk_size: 1 }, { chunk_size: 0 }]) {
    const said = failure(failed({ error_code: 'COACH_SPEC_STREAMED', message: 'toSpec() is unavailable here', ...(detail && { detail }) })).message
    assert.match(said, /toSpec\(\) is unavailable here\nNothing of this script was drawn\./)
    assert.doesNotMatch(said, /objects or more/)
  }
})

test('the script of draw refuses autoLayoutLabels before it moves anything, with its own words', () => {
  const script = scriptFor('d.autoLayoutLabels([])', 'mm')
  // The override comes after `save` and before the code of the AI, so the AI cannot call the real one.
  assert.ok(script.indexOf('d.autoLayoutLabels = ') > script.indexOf('d.save = '))
  assert.ok(script.indexOf('d.autoLayoutLabels = ') < script.indexOf('d.autoLayoutLabels([])'))
  const drawing = { save: () => {}, autoLayoutLabels: () => assert.fail('the real one ran'), toSpec: () => ({ entities: [] }) }
  class Drawing { constructor() { return drawing } toSpec() {} }
  const run = new Function('cad', script) as (cad: unknown) => unknown
  assert.throws(() => run({ Drawing }), /d\.autoLayoutLabels\(\) cannot be used here\. Place each name yourself with d\.text or d\.mtext\./)
})

test('the script of draw blocks prototype autoLayoutLabels/save bypasses and file-writing cad APIs, then restores them', () => {
  class Drawing {
    autoLayoutLabels() { assert.fail('prototype autoLayoutLabels ran') }
    save() { assert.fail('prototype save ran') }
    toSpec() { return { entities: [] } }
  }
  const realCreate = () => assert.fail('cad.create ran')
  const realAnnotate = () => assert.fail('cad.annotate ran')
  const realEdit = () => assert.fail('cad.edit ran')
  const realImportPdf = () => assert.fail('cad.importPdf ran')
  const realRender = () => assert.fail('cad.render ran')
  const realExportXlsx = () => assert.fail('cad.exportXlsx ran')
  const realCreateHistory = () => assert.fail('cad.createHistory ran')
  const realOpenHistory = () => assert.fail('cad.openHistory ran')
  const origProtoLabels = Drawing.prototype.autoLayoutLabels
  const origProtoSave = Drawing.prototype.save
  const cad = {
    Drawing,
    create: realCreate,
    annotate: realAnnotate,
    edit: realEdit,
    importPdf: realImportPdf,
    render: realRender,
    exportXlsx: realExportXlsx,
    createHistory: realCreateHistory,
    openHistory: realOpenHistory,
  }
  const run = (code: string) => (new Function('cad', scriptFor(code, 'mm')) as (c: unknown) => Json)(cad)

  assert.throws(() => run('Object.getPrototypeOf(d).autoLayoutLabels.call(d, [])'), /autoLayoutLabels\(\) cannot be used here/)
  assert.throws(() => run('cad.Drawing.prototype.autoLayoutLabels.call(d, [])'), /autoLayoutLabels\(\) cannot be used here/)
  assert.deepEqual(run('Object.getPrototypeOf(d).save.call(d, "out.dxf")'), { entities: [], wasSaved: true })
  assert.deepEqual(run('new cad.Drawing().save("out.dxf")'), { entities: [], wasSaved: true })
  for (const call of [
    'cad.create({}, "a.dxf")',
    'cad.annotate("a.dxf", "b.dxf", [])',
    'cad.edit("a.dxf", {}, "b.dxf")',
    'cad.importPdf("a.pdf", "b.dxf")',
    'cad.render("a.dxf", "a.png")',
    'cad.exportXlsx("a.dxf", "a.xlsx")',
    'cad.createHistory("a.dxf")',
    'cad.openHistory("a.dxf")',
    'require("__cad_native")',
    'globalThis.require("__cad_native")',
  ]) {
    assert.throws(() => run(call), /File-writing CAD APIs cannot be used in draw scripts/, call)
  }
  const gt = globalThis as Record<string, unknown>
  const hadReq = Object.prototype.hasOwnProperty.call(gt, 'require')
  const prevReq = gt.require
  const realRequire = () => assert.fail('globalThis.require ran')
  try {
    gt.require = realRequire
    assert.throws(() => run('globalThis.require("__cad_native")'), /File-writing CAD APIs cannot be used in draw scripts/)
    assert.equal(gt.require, realRequire)
    assert.deepEqual(run(''), { entities: [], wasSaved: false })
    assert.equal(gt.require, realRequire)
    delete gt.require
    assert.throws(() => run('globalThis.require("__cad_native")'), /File-writing CAD APIs cannot be used in draw scripts/)
    assert.equal(Object.prototype.hasOwnProperty.call(gt, 'require'), false)
  } finally {
    if (hadReq) gt.require = prevReq
    else delete gt.require
  }
  // Prototypes and host methods are restored cleanly after both throws and normal returns.
  assert.equal(Drawing.prototype.autoLayoutLabels, origProtoLabels)
  assert.equal(Drawing.prototype.save, origProtoSave)
  assert.equal(cad.create, realCreate)
  assert.equal(cad.annotate, realAnnotate)
  assert.equal(cad.edit, realEdit)
  assert.equal(cad.importPdf, realImportPdf)
  assert.equal(cad.render, realRender)
  assert.equal(cad.exportXlsx, realExportXlsx)
  assert.equal(cad.createHistory, realCreateHistory)
  assert.equal(cad.openHistory, realOpenHistory)
})
