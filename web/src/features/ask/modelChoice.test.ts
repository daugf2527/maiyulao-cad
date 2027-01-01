import assert from 'node:assert/strict'
import { test } from 'node:test'
import { ANTHROPIC, ANTIGRAVITY, type AiStatus, type SettingsChange } from '../../../shared/chat.ts'
import { activeProgramStatus, modelChoice } from './modelChoice.ts'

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

test('activeProgramStatus picks preferred harness, falls back to first ready, and handles standalone mode', () => {
  const multi: AiStatus = {
    state: 'ready',
    program: 'agy',
    programs: [
      { id: 'claude', name: 'Claude Code', service: ANTHROPIC, state: 'signed-out' },
      { id: 'agy', name: 'Antigravity', service: ANTIGRAVITY, state: 'ready', model: 'gemini-4-neon', models: [model('gemini-4-neon', 'low', 'high')] },
    ],
  }
  assert.equal(activeProgramStatus(multi).id, 'agy')
  assert.equal(activeProgramStatus(multi, 'claude').id, 'claude')
  assert.equal(activeProgramStatus({ state: 'missing' }).id, 'claude')
  assert.equal(activeProgramStatus({ state: 'missing' }).state, 'missing')
  const agyChoice = modelChoice(
    activeProgramStatus(multi, 'agy'),
    { agreed: [], search: false, program: 'agy', choices: { claude: { model: 'opus' }, agy: { model: 'gemini-4-neon', effort: 'low' } } },
    () => {},
    'agy',
  )
  assert.deepEqual([agyChoice.model?.id, agyChoice.effort], ['gemini-4-neon', 'low'])
})

test('a model is saved for the program of this chat, also when another window chose another program', () => {
  const sent: SettingsChange[] = []
  const { change } = modelChoice(status, { agreed: [], search: false, program: 'agy' }, (next) => sent.push(next), 'claude')
  change({ model: 'a' })
  change({ effort: null })
  change({ search: true })
  assert.deepEqual(sent, [{ program: 'claude', model: 'a' }, { program: 'claude', effort: null }, { search: true }])
})
