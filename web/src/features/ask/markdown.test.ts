import assert from 'node:assert/strict'
import { test } from 'node:test'
import { blocksOf, pieces, spansOf } from './markdown.ts'

test('reads what an answer is made of', () => {
  const answer = 'There are **198** doors:\n- DOOR-90: 120\n- DOOR-80: 78\n  on two layers\n\n| Block | Count |\n|---|---:|\n| `A` | 1 |\n| B \\| C | 2 |\nThat is all.\n\n```js\na\n\nb\n```\n3. three\n4. four'
  assert.deepEqual(pieces(answer).flatMap(blocksOf), [
    { kind: 'text', text: 'There are **198** doors:' },
    { kind: 'list', numbered: false, start: 1, items: ['DOOR-90: 120', 'DOOR-80: 78 on two layers'] },
    { kind: 'table', head: ['Block', 'Count'], rows: [['`A`', '1'], ['B | C', '2']] },
    { kind: 'text', text: 'That is all.' },
    { kind: 'code', text: 'a\n\nb' },
    { kind: 'list', numbered: true, start: 3, items: ['three', 'four'] },
  ])
  assert.deepEqual(spansOf('There are **198** `DOOR` 2*3*4'), [
    { text: 'There are ' }, { text: '198', style: 'strong' }, { text: ' ' }, { text: 'DOOR', style: 'code' }, { text: ' 2*3*4' },
  ])
})

test('half an answer never breaks, and keeps the pieces that are finished', () => {
  const answer = 'One **bold**\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```\ncode\n```\n\n- x'
  const finished = pieces(answer)
  for (let end = 0; end <= answer.length; end++) {
    const now = pieces(answer.slice(0, end))
    now.flatMap(blocksOf).forEach((block) => 'text' in block && spansOf(block.text))
    assert.deepEqual(now.slice(0, -1), finished.slice(0, Math.max(0, now.length - 1)), String(end))
  }
})

test('text that only looks like a table or a list stays text', () => {
  assert.deepEqual(blocksOf('a | b\nc - d'), [{ kind: 'text', text: 'a | b\nc - d' }])
  assert.deepEqual(blocksOf('-5 mm\n3.5 m'), [{ kind: 'text', text: '-5 mm\n3.5 m' }])
  assert.deepEqual(blocksOf('[here](https://example.com/?x=1) ![](https://example.com/a.png)').length, 1)
  assert.deepEqual(spansOf('[here](https://example.com)'), [{ text: '[here](https://example.com)' }])
})
