import assert from 'node:assert/strict'
import { test } from 'node:test'
import { AiError } from '../adapter.ts'
import { problemOf, Reader } from './reader.ts'

const read = (lines: object[], reader = new Reader(['look', 'ask'])) =>
  lines.flatMap((line) => reader.read(line as Record<string, unknown>))
const start = (id: string) => ({ type: 'stream_event', event: { type: 'message_start', message: { id } } })
const block = { type: 'stream_event', event: { type: 'content_block_start' } }
const piece = (text: string) => ({ type: 'stream_event', event: { type: 'content_block_delta', delta: { type: 'text_delta', text } } })
const whole = (id: string, ...content: object[]) => ({ type: 'assistant', message: { id, content } })
const words = (text: string) => ({ type: 'text', text })
const use = (name: string) => ({ type: 'tool_use', name, input: {} })

test('the whole message adds only what its pieces left out', () => {
  assert.deepEqual(read([start('a'), block, piece('Hel'), piece('lo'), whole('a', words('Hello'))]), ['Hel', 'lo'])
  assert.deepEqual(read([whole('a', words('Hello'))]), ['Hello'])
  assert.deepEqual(read([start('a'), block, piece('Hel'), whole('a', words('Hello'))]), ['Hel', 'lo'])
  // Two parts of one message come as two whole messages with the same name.
  assert.deepEqual(
    read([start('a'), block, piece('One'), whole('a', words('One')), whole('a', use('mcp__drawing__look')), block, piece('Two'), whole('a', words('Two'))]),
    ['One', '\n\nTwo'],
  )
  assert.deepEqual(read([whole('a', words('One')), whole('b', words('Two'))]), ['One', '\n\nTwo'])
})

test('thinking, other agents and other tools are not part of the answer', () => {
  const thinking = { type: 'stream_event', event: { type: 'content_block_delta', delta: { type: 'thinking_delta', thinking: 'Hm' } } }
  assert.deepEqual(read([start('a'), thinking, { ...piece('No'), parent_tool_use_id: 'x' }, whole('a', use('Bash'))]), [])
})

test('the input of one of our tools comes on piece by piece', () => {
  const begin = (name: string) => ({ type: 'stream_event', event: { type: 'content_block_start', content_block: { type: 'tool_use', id: 'u1', name, input: {} } } })
  const input = (partial_json: string) => ({ type: 'stream_event', event: { type: 'content_block_delta', delta: { type: 'input_json_delta', partial_json } } })
  assert.deepEqual(read([start('a'), begin('mcp__drawing__look'), input('{"a"'), input(':1}')]), [{ tool: 'look', use: 'u1', piece: '{"a"' }, { tool: 'look', use: 'u1', piece: ':1}' }])
  assert.deepEqual(read([start('a'), begin('Bash'), input('{"a"'), { ...input('x'), parent_tool_use_id: 'x' }]), [])
})

test('a search on the web starts and ends', () => {
  const result = (more = {}) => ({ type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'x', content: 'Links', ...more }] } })
  const search = { type: 'tool_use', id: 'x', name: 'WebSearch', input: { query: 'door width' } }
  assert.deepEqual(read([whole('a', search), result()]), [{ search: 'x', words: 'door width' }, { search: 'x', failed: false }])
  assert.deepEqual(read([result({ is_error: true })]), [{ search: 'x', failed: true }])
})

test('only our tools may be there, and all of them', () => {
  const init = (...tools: string[]) => ({ type: 'system', subtype: 'init', session_id: 's', tools })
  const codeOf = (line: object, search = false) => {
    try {
      read([line], new Reader(['look', 'ask'], search))
      return null
    } catch (error) {
      return (error as AiError).code
    }
  }
  assert.equal(codeOf(init('mcp__drawing__look', 'mcp__drawing__ask')), null)
  assert.equal(codeOf(init('mcp__drawing__look', 'mcp__drawing__ask', 'Read')), 'AI_NOT_SEALED')
  assert.equal(codeOf(init('mcp__drawing__look')), 'AI_FAILED')
  assert.equal(codeOf(init()), 'AI_FAILED')
  const ours = ['mcp__drawing__look', 'mcp__drawing__ask']
  assert.equal(codeOf(init(...ours, 'WebSearch')), 'AI_NOT_SEALED')
  assert.equal(codeOf(init(...ours, 'WebSearch'), true), null)
  assert.equal(codeOf(init(...ours), true), null, 'a service without search can still answer')
  assert.equal(codeOf(init(...ours, 'WebSearch', 'WebFetch'), true), 'AI_NOT_SEALED')
})

test('a limit that is only near does not stop the answer', () => {
  const reader = new Reader([])
  const limit = (status: string) => ({ type: 'rate_limit_event', rate_limit_info: { status, resetsAt: 5 } })
  read([limit('allowed_warning'), { type: 'result', is_error: false }], reader)
  assert.ok(reader.done)
  assert.throws(() => read([limit('rejected'), { type: 'result', is_error: true }]), (error: AiError) => error.code === 'AI_LIMIT' && error.resetsAt === 5000)
})

test('knows what Claude Code complains about', () => {
  const codes = ['Not logged in · Please run /login', 'This model needs 2.2.0 or newer is required', "error: unknown option '--tools'", 'API Error: 500', '', "There's an issue with the selected model (x). It may not exist or you may not have access to it."].map((said) => problemOf(said).code)
  assert.deepEqual(codes, ['AI_SIGNED_OUT', 'AI_TOO_OLD', 'AI_TOO_OLD', 'AI_FAILED', 'AI_FAILED', 'AI_MODEL'])
  for (const said of ['Prompt is too long', 'Request too large (max 32MB)', 'The PDF specified is password protected.', 'The PDF specified was not valid.', 'PDF too large (max 100 pages, 32MB)', 'Image was too large. Try a smaller one.', 'API Error: 400 Could not process image']) {
    assert.equal(problemOf(said).code, 'AI_TOO_MUCH', said)
  }
})
