import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'

const { window } = new JSDOM('<div id="root"></div>', { url: 'http://localhost/' })
Object.assign(globalThis, { window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })
const { act, createElement } = await import('react')
const { createRoot } = await import('react-dom/client')
const { useFiles } = await import('./useFiles.ts')
const { MAX_FILES } = await import('../../../shared/chat.ts')

test('every file that could not be added is named', async () => {
  let now!: ReturnType<typeof useFiles>
  const root = createRoot(window.document.getElementById('root')!)
  const Page = () => {
    now = useFiles()
    return null
  }
  await act(async () => root.render(createElement(Page)))
  await act(async () => {
    now.add([new File(['PK'], 'a.docx'), new File(['a,b'], 'b.csv'), new File([Uint8Array.from([0])], 'c.zip')])
    await new Promise((resolve) => setTimeout(resolve, 30))
  })
  assert.deepEqual(now.all.map(({ name }) => name), ['b.csv'])
  assert.deepEqual(now.problems, [{ name: 'a.docx', code: 'office' }, { name: 'c.zip', code: 'kind' }])
  await act(async () => now.set([]))
  assert.deepEqual([now.all, now.problems], [[], []])
  // The question that they were for is gone before they are read.
  await act(async () => {
    now.add([new File(['a,b'], 'late.csv'), new File(['PK'], 'late.docx')])
    now.set([])
    await new Promise((resolve) => setTimeout(resolve, 30))
  })
  assert.deepEqual([now.all, now.problems, now.isReading], [[], [], false])
  act(() => root.unmount())
})

test('two drops at the same time still stop at the most files', async () => {
  let now!: ReturnType<typeof useFiles>
  const root = createRoot(window.document.getElementById('root')!)
  const Page = () => {
    now = useFiles()
    return null
  }
  await act(async () => root.render(createElement(Page)))
  const drop = (from: string) => Array.from({ length: 6 }, (_, i) => new File(['a,b'], `${from}${i}.csv`))
  await act(async () => {
    now.add(drop('a'))
    now.add(drop('b'))
    await new Promise((resolve) => setTimeout(resolve, 100))
  })
  assert.equal(now.all.length, MAX_FILES)
  assert.deepEqual(now.problems.map(({ code }) => code), ['tooMany', 'tooMany'])
  act(() => root.unmount())
})

test('a PDF is refused at once when the program cannot read it', async () => {
  let now!: ReturnType<typeof useFiles>
  const root = createRoot(window.document.getElementById('root')!)
  const Page = () => {
    now = useFiles({ pdf: false })
    return null
  }
  await act(async () => root.render(createElement(Page)))
  await act(async () => {
    now.add([new File(['%PDF-1.7'], 'a.pdf'), new File(['a,b'], 'b.csv')])
    await new Promise((resolve) => setTimeout(resolve, 30))
  })
  assert.deepEqual(now.all.map(({ name }) => name), ['b.csv'])
  assert.deepEqual(now.problems, [{ name: 'a.pdf', code: 'noPdf' }])
  act(() => root.unmount())
})
