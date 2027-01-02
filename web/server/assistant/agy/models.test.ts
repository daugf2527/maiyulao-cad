import assert from 'node:assert/strict'
import { test } from 'node:test'
import { agyModelChoice, groupAgyModels } from './models.ts'

const RAW = ['gemini-4-neon-low', 'gemini-4-neon-high', 'gemini-4-neon-xhigh', 'gemini-3-flash-low', 'gemini-pro-orchestrator-neon'].map((modelId) => ({ modelId, name: modelId }))

test('groupAgyModels groups effort variants cleanly', () => {
  const grouped = groupAgyModels([
    { modelId: 'gemini-4-neon-high', name: 'Gemini Neon (High)' },
    { modelId: 'gemini-4-neon-low', name: 'Gemini Neon (Low)' },
    { modelId: 'gemini-4-neon-xhigh', name: 'Gemini Neon (XHigh)' },
    { modelId: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
  ], 'gemini-4-neon-high')
  assert.equal(grouped.model, 'gemini-4-neon')
  assert.deepEqual(grouped.models, [
    { id: 'gemini-4-neon', name: 'Gemini Neon', efforts: ['low', 'high', 'xhigh'], isOlder: false },
    { id: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)', efforts: [], isOlder: false },
  ])
})

test('only the exact model counts, and on Auto agy chooses its variant', () => {
  const choice = (model: string, effort?: string, current = 'gemini-4-neon-high', own = current) => agyModelChoice(model, effort, RAW, current, own)
  assert.deepEqual(choice('gemini-4-neon', 'xhigh'), ['gemini-4-neon-xhigh'])
  assert.deepEqual(choice('gemini-4-neon'), [], 'the variant that the session has stays')
  assert.deepEqual(choice('gemini-pro-orchestrator-neon'), ['gemini-pro-orchestrator-neon'])
  // Not `gemini-3-flash-low`, which is another model.
  assert.deepEqual(choice('gemini-3'), ['gemini-3'])
  assert.deepEqual(choice('gemini-3', 'low'), ['gemini-3'])
  // A copy of a session in which Low was chosen gets the model of a new session back first.
  assert.deepEqual(choice('gemini-4-neon', undefined, 'gemini-4-neon-low', 'gemini-4-neon-high'), ['gemini-4-neon-high'])
  assert.deepEqual(choice('gemini-3-flash', undefined, 'gemini-4-neon-low', 'gemini-4-neon-high'), ['gemini-4-neon-high', 'gemini-3-flash'])
  assert.deepEqual(agyModelChoice('gemini-4-neon', undefined, RAW), ['gemini-4-neon'])
})
