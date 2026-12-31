import assert from 'node:assert/strict'
import { test } from 'node:test'
import { matching, typedBefore, withQuestion } from './typed.ts'

const at = (text: string) => typedBefore(text, text.length)

test('a slash opens the ready questions only at the start', () => {
  assert.deepEqual(at('/'), { list: 'questions', query: '', from: 0 })
  assert.deepEqual(at('/ro'), { list: 'questions', query: 'ro', from: 0 })
  for (const text of ['a 1/2', 'and /ro', '/rooms please', ' /']) assert.equal(at(text), null, text)
})

test('an at sign opens the names, but not inside a word', () => {
  assert.deepEqual(at('How long is @Wa'), { list: 'names', query: 'Wa', from: 12 })
  assert.deepEqual(at('请看@墙'), { list: 'names', query: '墙', from: 2 })
  for (const text of ['me@example', 'a.b@c', 'done @Wall and', 'M-20@']) assert.equal(at(text), null, text)
})

test('only the text before the cursor counts', () => {
  assert.deepEqual(typedBefore('@Wa and more', 3), { list: 'names', query: 'Wa', from: 0 })
  assert.equal(typedBefore('@Wa', 0), null)
})

test('names that begin with the query come first, and the list has an end', () => {
  const all = ['curtain wall', 'Wall', 'door', 'wall 2'].map((name) => ({ name }))
  assert.deepEqual(matching(all, 'WALL', 9).map(({ name }) => name), ['Wall', 'wall 2', 'curtain wall'])
  assert.equal(matching(all, '', 2).length, 2)
})

test('a ready question takes nothing away that the person wrote', () => {
  const put = (text: string, cursor = text.length) => withQuestion(text, typedBefore(text, cursor), cursor, 'List every room')
  assert.equal(put('/ro'), 'List every room')
  assert.equal(put('/How long is the wall?', 1), 'List every room How long is the wall?')
  assert.equal(put('How long? '), 'How long? List every room')
})
