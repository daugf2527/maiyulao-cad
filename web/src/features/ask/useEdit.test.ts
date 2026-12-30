import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import type { Message } from './messages.ts'

// React looks for these when it loads, so everything with React in it is loaded after them.
const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement } = await import('react')
const { createRoot } = await import('react-dom/client')
const { useEdit } = await import('./useEdit.ts')
const { resend } = await import('./messages.ts')

test('a question whose files were cleared still says so when it comes back', async () => {
  const now: { edit: ReturnType<typeof useEdit> } = { edit: undefined! }
  const root = createRoot(window.document.getElementById('root')!)
  const Page = () => {
    now.edit = useEdit()
    return null
  }
  await act(async () => root.render(createElement(Page)))
  const old: Message = {
    id: 1, turn: 'a', service: 'Anthropic', question: 'One', text: 'One', mentions: [], parts: [], state: 'done', sentAt: 1,
    files: [{ id: 'x', name: 'plan.pdf', type: 'application/pdf', size: 9, data: '' }],
  }
  await act(async () => now.edit.start(old))
  assert.equal(now.edit.open?.filesCleared, true)
  const [sent] = resend([old], 1, { service: 'Anthropic' }, { question: 'New', text: 'New', mentions: [], files: [] })
  await act(async () => now.edit.start(sent!, true))
  assert.deepEqual([now.edit.open?.text, now.edit.open?.filesCleared], ['New', true])
  await act(async () => root.unmount())
})
