/** A slow answer that several requests can wait for together. */
export type Job = { answer: Promise<unknown>; stop: AbortController; waiting: number; done: boolean }
/** `keeps` is false for a drawing that was not used for a while. It still gets its answers, but nothing stays in memory. */
export type Jobs = { answers: Map<string, Job>; keeps: boolean }

export const newJobs = (): Jobs => ({ answers: new Map(), keeps: true })

const MAX_JOBS = 24

function start(make: (signal: AbortSignal) => Promise<unknown>): Job {
  const stop = new AbortController()
  const job: Job = { answer: make(stop.signal), stop, waiting: 0, done: false }
  job.answer.then(
    () => (job.done = true),
    () => (job.done = true),
  )
  return job
}

function remove(jobs: Jobs, key: string, job: Job) {
  if (jobs.answers.get(key) === job) jobs.answers.delete(key)
}

/** Keeps an answer that came along with another one, so nobody has to ask for it. */
export function remember(jobs: Jobs, key: string, answer: unknown) {
  if (jobs.keeps && !jobs.answers.has(key)) jobs.answers.set(key, { answer: Promise.resolve(answer), stop: new AbortController(), waiting: 0, done: true })
}

/** Drops the answers that are there. Somebody still waits for the work that is running, so it goes on. */
export function stopKeeping(jobs: Jobs) {
  jobs.keeps = false
  for (const [key, job] of jobs.answers) if (job.done) jobs.answers.delete(key)
}

/** Drops every answer and stops the work that is still running. */
export function clearJobs(jobs: Jobs) {
  for (const job of jobs.answers.values()) if (!job.done) job.stop.abort()
  jobs.answers.clear()
}

/**
 * Does the work once and keeps the answer. The work stops when everyone who asked has gone away,
 * such as after a page reload or an edit, so old jobs never pile up and slow the computer down.
 */
export function share<T>(jobs: Jobs, key: string, asker: AbortSignal, make: (signal: AbortSignal) => Promise<T>): Promise<T> {
  let job = jobs.answers.get(key)
  if (!job) {
    const oldest = [...jobs.answers].find(([, { done }]) => done)
    if (jobs.answers.size >= MAX_JOBS && oldest) jobs.answers.delete(oldest[0])
    job = start(make)
    jobs.answers.set(key, job)
    const made = job
    made.answer.then(
      () => !jobs.keeps && remove(jobs, key, made),
      () => remove(jobs, key, made),
    )
  }
  const current = job
  const leave = () => {
    current.waiting -= 1
    if (current.waiting > 0 || current.done) return
    remove(jobs, key, current)
    current.stop.abort()
  }
  current.waiting += 1
  if (asker.aborted) leave()
  else asker.addEventListener('abort', leave, { once: true })
  return current.answer as Promise<T>
}
