import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { AiStatus } from '../../../shared/chat.ts'
import { modelChoice } from './modelChoice.ts'

const model = (id: string, ...efforts: string[]) => ({ id, name: id, efforts, isOlder: false })
const status: AiStatus = { state: 'ready', model: 'b', models: [model('a', 'low', 'max'), model('b', 'low'), model('c')] }

test('uses what the person chose, but only what is there', () => {
  const chosen = (ai: AiStatus, saved: { model?: string; effort?: string }) => {
    const choice = modelChoice(ai, { agreed: [], search: false, ...saved }, () => {})
    return [choice.model?.id, choice.effort]
  }
  assert.deepEqual(chosen(status, {}), ['b', undefined])
  assert.deepEqual(chosen(status, { model: 'a', effort: 'max' }), ['a', 'max'])
  assert.deepEqual(chosen(status, { model: 'b', effort: 'max' }), ['b', undefined], 'this model has no such effort')
  assert.deepEqual(chosen({ ...status, models: status.models!.slice(1) }, { model: 'a' }), ['b', undefined], 'the model is no longer there')
  assert.deepEqual(chosen({ state: 'ready' }, { model: 'a' }), [undefined, undefined])
})
