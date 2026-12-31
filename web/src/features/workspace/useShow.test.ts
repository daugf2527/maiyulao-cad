import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { Shown } from '../../../shared/chat.ts'
import type { Box } from '../../../shared/types.ts'
import type { Focus } from '../viewer/selection/focus.ts'

// React looks for these when it loads, so everything with React in it is loaded after them.
const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement } = await import('react')
const { createRoot } = await import('react-dom/client')
const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
const { I18nContext } = await import('../../i18n/useI18n.ts')
const { en } = await import('../../i18n/en.ts')
const { isInUse, useShow } = await import('./useShow.ts')

type Options = Parameters<typeof useShow>[0]

const BOXES: Record<string, Box> = { A1: [0, 0, 1, 1], A2: [5, 5, 6, 6], A3: [8, 8, 9, 9] }
const ROOMS = [{ id: 1, bbox: [0, 0, 4, 4] }, { id: 2, bbox: [5, 0, 8, 4] }]
/** What is not there any more. */
let gone: Set<string>
let rooms: unknown[]
/** Requests wait for this. */
let gate: Promise<void> | undefined
let asked: string[]
globalThis.fetch = (async (url: string) => {
  asked.push(url)
  await gate
  if (url.includes('/rooms')) return Response.json({ rooms, rooms_total_area_m2: 0 })
  const handles = new URL(url, 'http://localhost').searchParams.get('handles')!.split(',').filter((handle) => !gone.has(handle))
  return Response.json({ units: null, truncated: false, entities: handles.map((handle_hex) => ({ handle_hex, bbox: BOXES[handle_hex], parts: [{ layer: 'Wall', bbox: BOXES[handle_hex] }, ...(handle_hex === 'A3' ? [{ layer: 'Glass', bbox: BOXES.A3 }] : [])] })) })
}) as typeof fetch

let went: { box: Box; by: 'person' | 'AI' }[]
let moves: number
let focus: Focus | null
let said: string[]
let layersOn: string[]
let show: ReturnType<typeof useShow>
let draw: (more?: Partial<Options>) => Promise<void>
let close: () => void

beforeEach(async () => {
  begun.clear()
  ;[gone, rooms, gate, asked, went, moves, focus, said, layersOn] = [new Set(), ROOMS, undefined, [], [], 0, null, [], []]
  const root = createRoot(window.document.getElementById('root')!)
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  let options: Omit<Options, 'focus'> = {
    docId: 'one', layout: 'Model', ready: true, isKnown: () => true, isOther: false, isBusy: () => false, isWorking: false, hidden: new Set(),
    viewer: { current: {
      moves: () => moves,
      follow: (box) => void went.push({ box, by: 'AI' }),
      focus: (box) => {
        moves += 1
        went.push({ box, by: 'person' })
      },
    } },
    onFocus: (next) => (focus = next), onSheet: (layout) => (options = { ...options, layout, ready: false }), onLayer: (name) => layersOn.push(name), notify: (words) => said.push(words),
  }
  const Page = () => {
    show = useShow({ ...options, focus })
    return null
  }
  draw = (more = {}) => act(async () => {
    options = { ...options, ...more }
    root.render(createElement(QueryClientProvider, { client }, createElement(I18nContext, { value: { t: en } as never }, createElement(Page))))
    await new Promise((resolve) => setTimeout(resolve, 5))
  })
  close = () => {
    act(() => root.unmount())
    // Its clean-up timers would keep the test running for minutes.
    client.clear()
  }
  await draw()
})
afterEach(() => close())

const place = (...handles: string[]): Shown => ({ docId: 'one', layout: 'Model', box: BOXES[handles[0]!]!, handles, count: handles.length })
const settle = () => draw()
const begun = new Set<string>()
const start = (turn = 'first') => {
  begun.add(turn)
  show.start(turn)
}
const follow = async (shown: Shown, turn = 'first') => {
  if (!begun.has(turn)) start(turn)
  await act(async () => show.follow(shown, turn))
  await settle()
}
const click = async (shown: Shown) => {
  await act(async () => show.goTo(shown))
  await settle()
}
const chosen = () => (focus?.kind === 'entities' ? focus.entities.map(({ handle_hex }) => handle_hex) : focus?.kind)

test('the view follows the AI, from one place to the next', async () => {
  await follow(place('A1'))
  await follow(place('A2', 'A3'))
  assert.deepEqual(went, [{ box: BOXES.A1, by: 'AI' }, { box: BOXES.A2, by: 'AI' }])
  assert.deepEqual(chosen(), ['A2', 'A3'])
})

test('two places at once end at the last one', async () => {
  let open = () => {}
  gate = new Promise((resolve) => (open = resolve))
  start()
  await act(async () => {
    show.follow(place('A1'), 'first')
    show.follow(place('A2'), 'first')
    open()
  })
  await settle()
  assert.deepEqual([went.length, chosen()], [1, ['A2']])
})

test('once the person moves the view, it is theirs until the next answer', async () => {
  await follow(place('A1'))
  moves += 1
  await follow(place('A2'))
  assert.deepEqual([went.length, chosen()], [1, ['A1']])
  await click(place('A2'))
  await follow(place('A3'))
  assert.deepEqual([went.length, chosen()], [2, ['A2']])
  await follow(place('A3'), 'second')
  assert.deepEqual([went.length, chosen()], [3, ['A3']])
})

test('something else that the person selected stays selected', async () => {
  await follow(place('A1'))
  focus = null
  await settle()
  await follow(place('A2'))
  assert.deepEqual([went.length, focus], [1, null])
})

test('nothing moves in the middle of a command, not even when it starts while the objects are looked up', async () => {
  await draw({ isBusy: () => true })
  await follow(place('A1'))
  await draw({ isBusy: () => false })
  let open = () => {}
  gate = new Promise((resolve) => (open = resolve))
  start()
  await act(async () => show.follow(place('A1'), 'first'))
  await draw({ isBusy: () => true, isWorking: true })
  open()
  await settle()
  assert.deepEqual([went, focus], [[], null])
  // A click is the person's own wish. The command keeps its objects.
  await click(place('A2'))
  assert.deepEqual([went, focus], [[{ box: BOXES.A2, by: 'person' }], null])
})

test('after a change of the drawing the AI moves nothing, and a click looks the objects up again', async () => {
  await draw({ docId: 'two' })
  await follow(place('A1'))
  await draw({ docId: 'one', isOther: true })
  await follow(place('A1'))
  await draw({ docId: 'two', isOther: false })
  assert.deepEqual([went, asked], [[], []])
  BOXES.A1 = [100, 0, 101, 1]
  await click({ ...place('A1', 'A2'), box: [0, 0, 6, 6] })
  BOXES.A1 = [0, 0, 1, 1]
  assert.match(asked[0]!, /docs\/two\/objects/)
  assert.deepEqual(went, [{ box: [5, 0, 101, 6], by: 'person' }], 'where they are now')
  gone = new Set(['A3'])
  await click(place('A3'))
  assert.deepEqual([went.length, said], [1, [en.ask.showGone]])
})

test('a change that lands while the objects are looked up is seen', async () => {
  let open = () => {}
  gate = new Promise((resolve) => (open = resolve))
  await act(async () => show.goTo(place('A1')))
  await draw({ docId: 'two' })
  open()
  await settle()
  assert.deepEqual([asked.map((url) => url.split('/')[3]), went.length], [['one', 'two'], 1])
})

test('a room is only shown when it is still the same one', async () => {
  const room: Shown = { docId: 'one', layout: 'Model', box: [5, 0, 8, 4], handles: [], room: 2 }
  await follow(room)
  assert.equal(focus?.kind === 'room' && focus.room.id, 2)
  // It has another number now, and then another shape.
  rooms = [{ id: 1, bbox: [5, 0, 8, 4] }]
  await draw({ docId: 'two' })
  await click(room)
  assert.equal(focus?.kind === 'room' && focus.room.id, 1)
  rooms = [{ id: 2, bbox: [5, 0, 9, 4] }]
  await draw({ docId: 'three' })
  await click(room)
  assert.deepEqual([went.length, said], [2, [en.ask.showGone]])
})

test('a click goes to the other sheet first', async () => {
  const other = { ...place('A1'), layout: 'A1 sheet' }
  await follow(other)
  await click(other)
  assert.deepEqual([went, asked], [[], []], 'the sheet is not there yet')
  await draw({ ready: true })
  assert.deepEqual([went.length, chosen()], [1, ['A1']])
  // Another sheet that the person chose in between wins.
  await click(place('A2'))
  await draw({ layout: 'Third', ready: true })
  await draw({ layout: 'Model' })
  assert.equal(went.length, 1)
})

test('an area is marked without any objects', async () => {
  await follow({ docId: 'one', layout: 'Model', box: [1, 1, 2, 2], handles: [] })
  assert.deepEqual([focus, asked], [{ kind: 'area', box: [1, 1, 2, 2] }, []])
})

test('objects that would not be seen turn their layer on', async () => {
  await draw({ hidden: new Set(['Other']) })
  await follow(place('A1'))
  assert.deepEqual(layersOn, [])
  await draw({ hidden: new Set(['Wall']) })
  await follow(place('A2'))
  assert.deepEqual([layersOn, said], [['Wall'], [en.ask.layersOn(1)]])
})

test('every object that it selects can be seen, also when others beside it can be seen anyway', async () => {
  await draw({ hidden: new Set(['Wall']) })
  await follow(place('A3'))
  assert.deepEqual(layersOn, [], 'a part of it is on a layer that is on')
  await follow(place('A1', 'A3'))
  assert.deepEqual(layersOn, ['Wall'])
})

test('a visit to another sheet ends the lead, although that sheet counts its moves from the start', async () => {
  start()
  await draw({ layout: 'Sheet' })
  await draw({ layout: 'Model' })
  await follow(place('A1'))
  assert.deepEqual([went, focus], [[], null])
  await follow(place('A1'), 'second')
  assert.equal(went.length, 1)
})

/** Runs this while the objects of the AI are looked up. */
const during = async (shown: Shown, change: () => unknown) => {
  let open = () => {}
  gate = new Promise((resolve) => (open = resolve))
  await act(async () => show.follow(shown, 'first'))
  await change()
  open()
  await settle()
  gate = undefined
}

test('what the person did since the question counts, also before the first place', async () => {
  start()
  moves += 1
  await follow(place('A1'))
  start()
  focus = { kind: 'area', box: [0, 0, 1, 1] }
  await settle()
  await follow(place('A1'))
  assert.deepEqual([went, chosen()], [[], 'area'])
})

test('what the person does while the objects are looked up counts for the rest of the answer', async () => {
  const changes = [() => (moves += 1), () => {
    focus = { kind: 'area', box: [0, 0, 1, 1] }
    return settle()
  }]
  for (const change of changes) {
    start()
    await during(place('A1'), change)
    await follow(place('A2'))
    assert.deepEqual(went, [])
  }
  for (const more of [{ isOther: true }, { layout: 'Other' }, { docId: 'two' }]) {
    await draw({ isOther: false, layout: 'Model', docId: 'one' })
    start()
    await during(place('A1'), () => draw(more))
    assert.deepEqual([went, said], [[], []], JSON.stringify(more))
  }
})

test('two places before the page is drawn again end at the last one', async () => {
  const area = (x: number): Shown => ({ docId: 'one', layout: 'Model', box: [x, 0, x + 1, 1], handles: [] })
  start()
  await act(async () => {
    show.follow(area(1), 'first')
    await Promise.resolve()
    await Promise.resolve()
    await Promise.resolve()
    show.follow(area(5), 'first')
  })
  await settle()
  assert.deepEqual(went.at(-1)?.box, [5, 0, 6, 1])
})

test('a click wins from the AI, also while its objects are looked up', async () => {
  start()
  let open = () => {}
  gate = new Promise((resolve) => (open = resolve))
  await act(async () => {
    show.goTo(place('A1'))
    show.follow(place('A2'), 'first')
    open()
  })
  await settle()
  assert.deepEqual([went.length, chosen()], [1, ['A1']])
})

test('the last of two clicks on another sheet counts', async () => {
  await click({ ...place('A1'), layout: 'Sheet' })
  await settle()
  await click({ ...place('A2'), layout: 'Sheet' })
  await draw({ ready: true })
  assert.deepEqual([went.length, chosen()], [1, ['A2']])
})

test('a handle of a version that was undone can be another object now', async () => {
  await draw({ docId: 'three', isKnown: (id) => id !== 'one' })
  await click(place('A1'))
  assert.deepEqual([went, asked, said], [[], [], [en.ask.showGone]])
})

test('it says how many objects are gone', async () => {
  gone = new Set(['A2'])
  await click(place('A1', 'A2', 'A3'))
  assert.deepEqual([chosen(), said], [['A1', 'A3'], [en.ask.showPartly(1)]])
})

test('the layer that it is about is turned on, also inside a block that can be seen', async () => {
  await draw({ hidden: new Set(['Glass']) })
  await follow({ ...place('A3'), layer: 'Glass' })
  // Too many to select, so it is only an area.
  await follow({ ...place('A1'), handles: [], count: 5000, layer: 'Glass' })
  assert.deepEqual(layersOn, ['Glass', 'Glass'])
})

test('the page knows what is only selected because an answer showed it', async () => {
  await follow(place('A1'))
  assert.equal(show.isPointed, true)
  focus = { kind: 'entities', entities: [] }
  await settle()
  assert.equal(show.isPointed, false)
  focus = null
  await settle()
  assert.equal(show.isPointed, false)
})

test('a command, typed words, a drag, a card and an open menu are not disturbed', () => {
  const { document } = window
  const card = document.body.appendChild(document.createElement('div'))
  const field = card.appendChild(document.createElement('input'))
  const idle = { isWorking: false, typed: '', isDragging: false, card }
  assert.equal(isInUse(idle), false)
  for (const more of [{ isWorking: true }, { typed: 'l' }, { isDragging: true }]) assert.equal(isInUse({ ...idle, ...more }), true)
  field.focus()
  assert.equal(isInUse(idle), true)
  field.blur()
  field.setAttribute('aria-haspopup', 'menu')
  field.setAttribute('aria-expanded', 'true')
  assert.equal(isInUse(idle), true)
  field.removeAttribute('aria-haspopup')
  field.setAttribute('role', 'combobox')
  assert.equal(isInUse(idle), true, 'the results of a search are open')
  card.remove()
})

test('only a click says that the objects could not be looked up', async () => {
  start()
  gate = Promise.reject(new TypeError('no network'))
  await follow(place('A1'))
  assert.deepEqual(said, [])
  await click(place('A1'))
  assert.deepEqual([said.length, went], [1, []])
})

test('a question before the sheet is there, and objects that the page reads again, are not the person', async () => {
  const viewer = { moves: () => moves, focus: () => {}, follow: (box: Box) => void went.push({ box, by: 'AI' as const }) }
  await draw({ viewer: { current: null }, ready: false })
  const entity = (more: object) => ({ handle_hex: 'A3', bbox: BOXES.A3, parts: [], ...more })
  const select = (more: object) => (focus = { kind: 'entities', entities: [entity(more)] } as unknown as Focus)
  select({ text: 'old' })
  await settle()
  start()
  select({ text: 'new' })
  await draw({ viewer: { current: viewer }, ready: true })
  await follow(place('A1'))
  assert.deepEqual([went.length, chosen()], [1, ['A1']])
  // As many, but others.
  select({})
  await settle()
  await follow(place('A2'))
  assert.deepEqual(chosen(), ['A3'])
})

test('a click on another sheet ends what is still looked up for this one', async () => {
  let open = () => {}
  gate = new Promise((resolve) => (open = resolve))
  await act(async () => show.goTo(place('A1')))
  await act(async () => {
    show.goTo({ ...place('A2'), layout: 'Sheet' })
    open()
  })
  await settle()
  assert.deepEqual([went, focus], [[], null])
})

test('going back to Before cancels a click even when the lookup finishes after returning to After', async () => {
  let open = () => {}
  gate = new Promise((resolve) => (open = resolve))
  await act(async () => show.goTo(place('A1')))
  await act(async () => show.forget())
  await draw({ isOther: true })
  await draw({ isOther: false })
  open()
  await settle()
  assert.deepEqual([went, focus], [[], null])
})

test('Before never shows the area or room from the answer about After', async () => {
  for (const room of [undefined, 2]) {
    await draw({ isOther: false })
    await click({ docId: 'one', layout: 'Model', handles: [], box: [5, 0, 8, 4], room })
    assert.equal(chosen(), room === undefined ? 'area' : 'room')
    await act(async () => show.forget())
    await draw({ isOther: true })
    assert.equal(focus, null)
    assert.equal(show.isPointed, false)
  }
})

test('leaving After also clears a highlight just queued before the next render', async () => {
  await draw({ viewer: { current: { moves: () => 0, follow: () => {}, focus: () => show.forget() } } })
  for (const room of [undefined, 2]) {
    await click({ docId: 'one', layout: 'Model', handles: [], box: [5, 0, 8, 4], room })
    assert.equal(focus, null)
  }
})
