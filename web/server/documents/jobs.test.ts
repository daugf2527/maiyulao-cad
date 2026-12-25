import assert from 'node:assert/strict'
import { test } from 'node:test'
import { clearJobs, newJobs, remember, share, stopKeeping } from './jobs.ts'

/** Work that only ends when it is told to. */
function slowWork() {
  const state = { runs: 0, stopped: false, finish: undefined as ((value: string) => void) | undefined }
  const make = (signal: AbortSignal) => {
    state.runs += 1
    return new Promise<string>((resolve, reject) => {
      state.finish = resolve
      signal.addEventListener('abort', () => {
        state.stopped = true
        reject(new Error('stopped'))
      })
    })
  }
  return { state, make }
}

test('two people asking the same question share one job', async () => {
  const jobs = newJobs()
  const { state, make } = slowWork()
  const answers = [share(jobs, 'a', new AbortController().signal, make), share(jobs, 'a', new AbortController().signal, make)]
  state.finish?.('done')
  assert.deepEqual(await Promise.all(answers), ['done', 'done'])
  assert.equal(await share(jobs, 'a', new AbortController().signal, make), 'done')
  assert.equal(state.runs, 1)
})

test('a job stops only after the last person has left', async () => {
  const jobs = newJobs()
  const { state, make } = slowWork()
  const [first, second] = [new AbortController(), new AbortController()]
  const answers = Promise.allSettled([share(jobs, 'a', first.signal, make), share(jobs, 'a', second.signal, make)])
  first.abort()
  assert.equal(state.stopped, false)
  second.abort()
  assert.equal(state.stopped, true)
  assert.equal((await answers).every((a) => a.status === 'rejected'), true)
  assert.equal(jobs.answers.size, 0)
})

test('leaving after the answer keeps it', async () => {
  const jobs = newJobs()
  const asker = new AbortController()
  await share(jobs, 'a', asker.signal, () => Promise.resolve(1))
  asker.abort()
  assert.equal(jobs.answers.size, 1)
})

test('a failed job is not kept, and clearing stops running work', async () => {
  const jobs = newJobs()
  const asker = new AbortController().signal
  await assert.rejects(share(jobs, 'bad', asker, () => Promise.reject(new Error('no'))))
  assert.equal(jobs.answers.size, 0)
  const { state, make } = slowWork()
  const answer = assert.rejects(share(jobs, 'a', asker, make))
  clearJobs(jobs)
  assert.equal(state.stopped, true)
  await answer
})

test('jobs that keep nothing still finish, but remember nothing', async () => {
  const jobs = newJobs()
  const { state, make } = slowWork()
  remember(jobs, 'old', 1)
  const answer = share(jobs, 'a', new AbortController().signal, make)
  stopKeeping(jobs)
  assert.deepEqual([state.stopped, [...jobs.answers.keys()]], [false, ['a']])
  remember(jobs, 'new', 1)
  state.finish?.('done')
  assert.equal(await answer, 'done')
  assert.equal(jobs.answers.size, 0)
})
