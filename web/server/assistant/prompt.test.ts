import assert from 'node:assert/strict'
import { test } from 'node:test'
import { BUILDINGS } from './draw/buildings.ts'
import { DRAW, EXAMPLE } from './draw/words.ts'
import { instructionsFor } from './prompt.ts'
import { toolsFor } from './tools.ts'

/** Claude Code cuts what is longer, without a word. Older versions do it here, newer ones at twice as much. */
const MAX_DESCRIPTION = 2048

test('no description of a tool is so long that the AI program cuts it, and the rules for drawing reach the AI', () => {
  const nothing = {} as never
  const tools = [...toolsFor(nothing, nothing, nothing), { name: 'draw', description: DRAW }]
  assert.ok(tools.length >= 5)
  for (const { name, description } of tools) assert.ok(description.length <= MAX_DESCRIPTION, `${name}: ${description.length}`)
  for (const part of [EXAMPLE, BUILDINGS]) assert.ok(instructionsFor(true).includes(part))
})

test('without the tool to draw, the AI never reads about one', () => {
  assert.doesNotMatch(instructionsFor(false), /\bdraft|draws|- draw:|After drawing|undefined/)
  assert.match(instructionsFor(false), /cannot draw, move, change or delete/)
})
