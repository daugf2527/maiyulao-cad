import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement, useState } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import type { DimStyle, Entity, Shape } from '../../../shared/types.ts'
import type { Edit, PickStatus } from '../../lib/types.ts'
import { NEEDS_SELECTION } from './changes/scripts.ts'
import { useCommand } from './useCommand.ts'

const LINE: Entity = { handle_hex: 'A1', etype: 'LINE', layer: '0', bbox: [0, 0, 10, 10], text: null, length: 14, area: 0, parts: [] }
let page: JSDOM
let root: Root
let command: ReturnType<typeof useCommand>
let selection: Entity[]
let select: (entities: Entity[]) => void
let edits: Edit[]
let drawn: Shape[][]
let editable: boolean
let picks: PickStatus

type Seen = { command: typeof command; selection: Entity[]; select: typeof select }
function Page({ onRender }: { onRender: (seen: Seen) => void }) {
  const [chosen, setChosen] = useState<Entity[]>([])
  const running = useCommand({
    selection: chosen, picks, finder: null, canEdit: () => editable, textHeight: 1, patternUnit: 1, dimStyle: { name: 'A', height: 1 } as DimStyle,
    onEdit: (edit) => {
      edits.push(edit)
      if (edit.action.op !== 'copy') setChosen([])
    },
    onProblem: () => {}, onDraw: (shapes) => void drawn.push(shapes), onZoom: () => {}, onUndo: () => true, onSelectAll: () => {}, onSelectPrevious: () => {},
    onClear: () => setChosen([]),
    onDrop: () => setChosen([]),
  })
  onRender({ command: running, selection: chosen, select: setChosen })
  return null
}

beforeEach(() => {
  page = new JSDOM('<div id="root"></div>')
  Object.assign(globalThis, { window: page.window, document: page.window.document, IS_REACT_ACT_ENVIRONMENT: true })
  edits = []
  drawn = []
  editable = true
  picks = 'ready'
  root = createRoot(page.window.document.querySelector('#root')!)
  act(() => root.render(createElement(Page, { onRender: (seen) => ({ command, selection, select } = seen) })))
})
afterEach(() => {
  act(() => root.unmount())
  page.window.close()
})

for (const tool of NEEDS_SELECTION) {
  test(`${tool}: what was picked for it is let go when it is cancelled`, () => {
    act(() => command.start(tool))
    act(() => select([LINE]))
    act(() => command.stop())
    assert.deepEqual(selection, [])
    // So the next ERASE asks, and does not erase at once.
    act(() => command.start('erase'))
    assert.equal(command.prompt, 'objects')
    assert.deepEqual(edits, [])
  })
}

test('it is let go after the objects were confirmed too', () => {
  act(() => command.start('move'))
  act(() => select([LINE]))
  act(() => command.enter())
  assert.equal(command.prompt, 'base')
  act(() => command.point({ x: 0, y: 0 }))
  act(() => command.stop())
  assert.deepEqual(selection, [])
})

test('the button of another command cancels the first one', () => {
  act(() => command.start('move'))
  act(() => select([LINE]))
  act(() => command.start('erase'))
  assert.equal(command.prompt, 'objects')
  assert.deepEqual([selection, edits], [[], []])
})

test('what was selected before the command stays selected', () => {
  act(() => select([LINE]))
  act(() => command.start('move'))
  assert.equal(command.prompt, 'base')
  act(() => command.stop())
  assert.deepEqual(selection, [LINE])
  act(() => command.start('erase'))
  assert.equal(edits.length, 1)
})

test('objects that were picked again count as picked for the command', () => {
  act(() => select([LINE]))
  act(() => command.start('move'))
  // The person closes the card of the object, so the command asks again.
  act(() => select([]))
  assert.equal(command.prompt, 'objects')
  act(() => select([LINE]))
  assert.equal(command.prompt, 'objects')
  act(() => command.enter())
  assert.equal(command.prompt, 'base')
  act(() => command.stop())
  assert.deepEqual(selection, [])
})

test('COPY keeps an earlier selection until it has made a copy', () => {
  act(() => select([LINE]))
  act(() => command.start('copy'))
  act(() => command.point({ x: 0, y: 0 }))
  act(() => command.stop())
  assert.deepEqual(selection, [LINE])
  act(() => command.start('copy'))
  act(() => command.point({ x: 0, y: 0 }))
  act(() => command.point({ x: 5, y: 0 }))
  act(() => command.stop())
  assert.deepEqual([selection, edits.length], [[], 1])
})

test('a distance ends after two points, and its answer stays until Escape or the next command', () => {
  const measure = () => {
    act(() => command.start('distance'))
    act(() => command.point({ x: 0, y: 0 }))
    act(() => command.point({ x: 3, y: 4 }))
  }
  const answer = { from: { x: 0, y: 0 }, to: { x: 3, y: 4 } }
  measure()
  assert.deepEqual([command.tool, command.prompt, command.measured], ['select', null, answer])
  // Looking at it from closer by.
  act(() => command.start('zoom'))
  act(() => command.enter())
  act(() => command.start('pan'))
  act(() => command.stop())
  assert.deepEqual(command.measured, answer)
  act(() => command.stop())
  assert.equal(command.measured, null)

  measure()
  act(() => command.start('distance'))
  assert.deepEqual([command.measured, command.from], [null, null])
  // Half a measurement leaves nothing behind.
  act(() => command.point({ x: 1, y: 1 }))
  act(() => command.stop())
  assert.deepEqual([command.tool, command.measured], ['select', null])
})

test('only the second corner of a box is one, so ortho leaves it alone', () => {
  const boxed = () => {
    const before = command.boxed
    act(() => command.point({ x: 0, y: 0 }))
    return [before, command.boxed]
  }
  act(() => command.start('mtext'))
  assert.deepEqual(boxed(), [false, true])
  act(() => command.start('rectangle'))
  assert.equal(boxed()[1], true)
  act(() => command.start('line'))
  assert.deepEqual(boxed(), [false, false])
  act(() => command.stop())
  // One cell of ARRAY.
  act(() => select([LINE]))
  act(() => command.start('array'))
  act(() => command.word('r'))
  for (const count of [2, 3]) act(() => void command.word(String(count)))
  assert.deepEqual(boxed(), [false, true])
})

test('a new text height counts for the next text, also when nothing was typed', () => {
  const box = (height?: number) => {
    act(() => command.start('mtext'))
    act(() => command.point({ x: 0, y: 0 }))
    if (height) {
      act(() => void command.word('h'))
      act(() => void command.word(String(height)))
    }
    act(() => command.point({ x: 10, y: 5 }))
    return command.writing!
  }
  const empty = box(7)
  act(() => empty.onFinish(''))
  assert.equal(box().height, 7)
  // Another button in the middle of it.
  box(9)
  act(() => command.start('line'))
  assert.equal(box().height, 9)
})

test('a leader knows when earlier lines are not in the drawing yet', () => {
  act(() => command.start('leader'))
  act(() => command.point({ x: 0, y: 0 }))
  act(() => command.point({ x: 5, y: 5 }))
  act(() => command.enter())
  assert.equal(command.writing?.earlier, false)
  act(() => command.writing!.onLine('one'))
  assert.equal(command.writing?.earlier, true)
})

test('DRAWORDER accepts a preselection or a new selection and only offers supported options', () => {
  act(() => select([LINE]))
  act(() => command.start('drawOrder'))
  assert.deepEqual(command.options, ['under', 'front', 'back'])
  assert.equal(command.word('A'), false)
  act(() => { assert.equal(command.word('F'), true) })
  act(() => command.start('drawOrder'))
  assert.equal(command.prompt, 'objects')
  act(() => select([LINE]))
  act(() => command.enter())
  act(() => { assert.equal(command.word('back'), true) })
  assert.deepEqual(edits.map((e) => e.action), [{ op: 'draw_order', to: 'front' }, { op: 'draw_order', to: 'back' }])
})

test('Under takes a second selection, never moves its references and cancels cleanly', () => {
  const subjects = [LINE, { ...LINE, handle_hex: 'B2' }]
  const references = [{ ...LINE, handle_hex: 'D4' }, { ...LINE, handle_hex: 'E5' }]
  for (const cancel of [true, false]) {
    act(() => select(subjects))
    act(() => command.start('drawOrder'))
    act(() => { assert.ok(command.word('U')) })
    assert.equal(command.mode, 'select')
    assert.equal(command.prompt, 'references')
    assert.deepEqual(selection, [])
    act(() => select(references))
    assert.ok(command.canFinish)
    act(() => cancel ? command.stop() : command.enter())
    assert.deepEqual(selection, [])
    assert.equal(command.tool, 'select')
    assert.equal(edits.length, cancel ? 0 : 1)
  }
  assert.deepEqual(edits[0], { action: { op: 'draw_order', below: ['D4', 'E5'] }, targets: subjects })
})

test('Under ignores a self-reference and lets the person try again', () => {
  act(() => select([LINE]))
  act(() => command.start('drawOrder'))
  act(() => { command.word('under') })
  act(() => select([LINE]))
  act(() => command.enter())
  assert.equal(command.prompt, 'references')
  assert.equal(edits.length, 0)
  act(() => select([LINE, { ...LINE, handle_hex: 'B2' }]))
  act(() => command.enter())
  assert.deepEqual(edits[0]?.action, { op: 'draw_order', below: ['B2'] })
})

test('a reference on the read-only comparison cannot reorder the current drawing', () => {
  act(() => select([LINE]))
  act(() => command.start('drawOrder'))
  act(() => { command.word('under') })
  editable = false
  act(() => select([{ ...LINE, handle_hex: 'B2' }]))
  act(() => command.enter())
  assert.deepEqual(edits, [])
  assert.equal(command.tool, 'select')
})

test('Under waits for a delayed reference and Escape cancels a pending confirmation', () => {
  const first = { ...LINE, handle_hex: 'B2' }
  const last = { ...LINE, handle_hex: 'C3' }
  for (const outcome of ['cancel', 'failed', 'ready']) {
    act(() => select([LINE]))
    act(() => command.start('drawOrder'))
    act(() => { command.word('U') })
    picks = 'pending'
    act(() => select([first]))
    act(() => command.enter())
    assert.equal(edits.length, 0)
    if (outcome === 'cancel') act(() => command.stop())
    picks = outcome === 'failed' ? 'failed' : 'ready'
    act(() => select(outcome === 'failed' ? [first] : [first, last]))
    assert.equal(edits.length, outcome === 'ready' ? 1 : 0)
    if (outcome === 'failed') act(() => command.stop())
  }
  assert.deepEqual(edits[0]?.action, { op: 'draw_order', below: ['B2', 'C3'] })
})

test('a drawing that gets locked during a command lets it wait, and nothing is written', () => {
  act(() => command.start('line'))
  act(() => command.point({ x: 0, y: 0 }))
  act(() => command.point({ x: 10, y: 0 }))
  editable = false
  act(() => command.enter())
  assert.deepEqual([drawn.length, command.tool, command.shapes.length], [0, 'line', 1])
  act(() => command.stop())
  assert.deepEqual([drawn.length, command.tool], [0, 'select'])
})

test('it can end the same command once the drawing is free again', () => {
  act(() => command.start('line'))
  act(() => command.point({ x: 0, y: 0 }))
  act(() => command.point({ x: 10, y: 0 }))
  editable = false
  act(() => command.enter())
  editable = true
  act(() => command.enter())
  assert.deepEqual([drawn.length, command.tool], [1, 'select'])
})

test('a shape that its last point finishes waits for that point', () => {
  act(() => command.start('circle'))
  act(() => command.point({ x: 0, y: 0 }))
  editable = false
  act(() => command.point({ x: 5, y: 0 }))
  assert.deepEqual([drawn.length, command.tool], [0, 'circle'])
  editable = true
  act(() => command.point({ x: 5, y: 0 }))
  assert.deepEqual([drawn.length, command.tool], [1, 'select'])
})

test('a change waits too, with what it was told so far', () => {
  act(() => command.start('move'))
  act(() => select([LINE]))
  act(() => command.enter())
  act(() => command.point({ x: 0, y: 0 }))
  editable = false
  act(() => command.point({ x: 5, y: 0 }))
  assert.deepEqual([edits.length, command.tool, command.prompt], [0, 'move', 'second'])
  editable = true
  act(() => command.point({ x: 5, y: 0 }))
  assert.equal(edits.length, 1)
})

test('a text that cannot be written now stays in its box', () => {
  act(() => command.start('text'))
  act(() => command.point({ x: 0, y: 0 }))
  act(() => command.enter())
  act(() => command.enter())
  editable = false
  act(() => assert.equal(command.writing?.onFinish('Room'), false))
  assert.deepEqual([drawn.length, command.mode], [0, 'write'])
  editable = true
  act(() => assert.equal(command.writing?.onFinish('Room'), true))
  assert.equal(drawn.length, 1)
})
