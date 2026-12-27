import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { AiStatus } from '../../../shared/chat.ts'

const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, localStorage: window.localStorage, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement } = await import('react')
const { createRoot } = await import('react-dom/client')
const { useModel } = await import('./useModel.ts')

const model = (id: string, ...efforts: string[]) => ({ id, name: id, efforts, isOlder: false })
const status: AiStatus = { state: 'ready', model: 'b', models: [model('a', 'low', 'max'), model('b', 'low'), model('c')] }

test('remembers the model and the effort, but uses only what is there', async () => {
  let now!: ReturnType<typeof useModel>
  const open = async (ai: AiStatus) => {
    const root = createRoot(window.document.getElementById('root')!)
    const Page = () => {
      now = useModel(ai)
      return null
    }
    await act(async () => root.render(createElement(Page)))
    return () => act(() => root.unmount())
  }
  const chosen = () => [now.model?.id, now.effort]
  let close = await open(status)
  assert.deepEqual(chosen(), ['b', undefined])
  await act(async () => now.setModel('a'))
  await act(async () => now.setEffort('max'))
  assert.deepEqual(chosen(), ['a', 'max'])
  await act(async () => now.setModel('b'))
  assert.deepEqual(chosen(), ['b', undefined], 'this model has no such effort')
  await act(async () => now.setModel('a'))
  assert.equal(now.search, false)
  await act(async () => now.setSearch(true))
  close()

  close = await open(status)
  assert.deepEqual([...chosen(), now.search], ['a', 'max', true])
  close()
  close = await open({ ...status, models: status.models!.slice(1) })
  assert.deepEqual(chosen(), ['b', undefined], 'the model is no longer there')
  close()
  close = await open({ state: 'ready' })
  assert.deepEqual(chosen(), [undefined, undefined])
  close()
})
