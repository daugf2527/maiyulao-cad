import assert from 'node:assert/strict'
import { test } from 'node:test'
import { groupAgyModels, parseAgyModelsOutput, resolveAgyModelId } from './models.ts'

test('groupAgyModels and parseAgyModelsOutput group effort variants cleanly', () => {
  const parsed = parseAgyModelsOutput([
    '\r⠋ Fetching available models...\rgemini-4-neon-high            Gemini Neon (High)',
    'gemini-4-neon-low             Gemini Neon (Low)',
    'gemini-4-neon-xhigh           Gemini Neon (XHigh)',
    'gemini-pro-orchestrator-neon  Orchestrator (Neon)',
  ].join('\n'))
  assert.equal(parsed.length, 4)
  const grouped = groupAgyModels(parsed, 'gemini-4-neon-high')
  assert.equal(grouped.model, 'gemini-4-neon')
  assert.deepEqual(grouped.models, [
    { id: 'gemini-4-neon', name: 'Gemini Neon', efforts: ['low', 'high', 'xhigh'], isOlder: false },
    { id: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)', efforts: [], isOlder: false },
  ])
  assert.equal(resolveAgyModelId('gemini-4-neon', 'xhigh', parsed), 'gemini-4-neon-xhigh')
  assert.equal(resolveAgyModelId('gemini-pro-orchestrator-neon', undefined, parsed), 'gemini-pro-orchestrator-neon')
})
