import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { appendFileSync, copyFileSync, mkdirSync } from 'node:fs'
import path from 'node:path'
import { after, test } from 'node:test'
import { ANTHROPIC, type ChatEvent, type DraftStep } from '../../../shared/chat.ts'
import { runCli } from '../../cli/run.ts'
import { addSample, cleanUp, createDoc, getDoc } from '../../documents/store.ts'
import { askChat, decide, endChat, stopChats } from '../chats.ts'

/**
 * Lets the real Claude Code draw. Each request is one message of your plan, so nothing runs this by itself:
 * `DRAW_REAL=1,2 DRAW_OUT=<folder> npx tsx --test server/assistant/draw/draw.real.ts` sends requests 1 and 2.
 */
const chosen = new Set((process.env.DRAW_REAL ?? '').split(',').filter(Boolean).map(Number))
const out = process.env.DRAW_OUT ?? ''
after(() => {
  stopChats()
  cleanUp()
})

// The CLI makes no drawing without any object.
const EMPTY = { units: 'mm', layers: [{ name: 'Wall', color: 5 }, { name: 'Door', color: 30 }, { name: 'Dimension', color: 4 }], entities: [{ type: 'text', at: [0, 8000], value: 'GROUND FLOOR', height: 300 }] }
const empty = () => createDoc('empty.dwg', { bytes: 100_000 }, (file) => runCli(['annotate', '--create', '-', `--out=${file}`], { input: JSON.stringify(EMPTY) }))
const canteen = () => addSample('canteen.dwg')
const imperial = () => addSample('architectural_example-imperial.dwg')

const REQUESTS = [
  { open: empty, question: 'Draw a 4 x 3 m room with a door.' },
  { open: empty, question: 'Draw a grid of 5 x 5 columns, 6 m apart, with axes.' },
  { open: empty, question: 'Draw a 4 x 3 m room with walls of 200 mm, a 900 mm door in the south wall and a dimension on each side.' },
  { open: canteen, question: 'Draw a 4 x 3 m room with walls of 200 mm, a 900 mm door in the south wall and a dimension on each side, to the right of the ground floor plan.' },
  { open: imperial, question: 'Add a 10 x 8 ft room with a 3 ft door and dimensions, right of the building.' },
  { open: canteen, question: '在平面图右边画一个 4 x 3 米的房间，带一扇 900 的门和尺寸标注。' },
  { open: imperial, question: 'Draw a bathroom of 6 x 8 ft with a door, below the building.' },
]

for (const [i, { open, question }] of REQUESTS.entries()) {
  const number = i + 1
  test(question, { skip: !chosen.has(number), timeout: 400_000 }, async () => {
    assert.ok(out, 'DRAW_OUT is missing')
    mkdirSync(out, { recursive: true })
    const doc = await open()
    const chat = randomUUID()
    const began = Date.now()
    const steps: (DraftStep & { ms: number })[] = []
    const events: (ChatEvent & { ms: number })[] = []
    await askChat(doc, { chat, turn: randomUUID(), after: [], question: process.env.DRAW_QUESTION ?? question, layout: 'Model', selected: [], service: ANTHROPIC }, new AbortController().signal, (event) => {
      const ms = Date.now() - began
      events.push({ ...event, ms })
      if (event.type === 'draw') steps.push(...event.steps.map((step) => ({ ...step, ms })))
    })
    const name = path.join(out, `${number}`)
    for (const event of events) appendFileSync(`${name}.jsonl`, `${JSON.stringify(event)}\n`)
    copyFileSync(doc.file, `${name}-before.dwg`)
    const draft = events.find((event) => event.type === 'draft')
    if (draft?.type === 'draft') {
      const { doc: kept } = await decide(chat, draft.draft, { doc: doc.id, last: Infinity })
      copyFileSync(getDoc(kept!.id).file, `${name}-after.dwg`)
    }
    const times = steps.map(({ ms }) => ms)
    const text = events.map((event) => (event.type === 'text' ? event.text : '')).join('')
    console.log(JSON.stringify({ number, steps: steps.length, first: times[0], last: times.at(-1), all: events.at(-1)?.ms, longestGap: Math.max(0, ...times.slice(1).map((ms, k) => ms - times[k]!)), end: events.at(-1), text }))
    await endChat(chat)
  })
}
