import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'
import { JSDOM } from 'jsdom'
import { act, createElement, useState } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import type { DimStyle, Entity } from '../../../shared/types.ts'
import type { Edit } from '../../lib/types.ts'
import { NEEDS_SELECTION } from './changes/scripts.ts'
import { useCommand } from './useCommand.ts'

const LINE: Entity = { handle_hex: 'A1', etype: 'LINE', layer: '0', bbox: [0, 0, 10, 10], text: null, length: 14, area: 0, parts: [] }
let page: JSDOM
let root: Root
let command: ReturnType<typeof useCommand>
let selection: Entity[]
let select: (entities: Entity[]) => void
let edits: Edit[]

type Seen = { command: typeof command; selection: Entity[]; select: typeof select }
function Page({ onRender }: { onRender: (seen: Seen) => void }) {
  const [chosen, setChosen] = useState<Entity[]>([])
  const running = useCommand({
    selection: chosen, finder: null, canEdit: () => true, textHeight: 1, patternUnit: 1, dimStyle: { name: 'A', height: 1 } as DimStyle,
    onEdit: (edit) => {
      edits.push(edit)
      if (edit.action.op !== 'copy') setChosen([])
    },
    onProblem: () => {}, onDraw: () => {}, onZoom: () => {}, onUndo: () => true, onSelectAll: () => {}, onSelectPrevious: () => {},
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
