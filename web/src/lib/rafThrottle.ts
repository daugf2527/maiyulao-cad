export type RafThrottle = {
  /** Invoke immediately on the leading edge and coalesce intra-frame calls into one trailing frame tick. */
  schedule: () => void
  /** Execute any pending trailing call synchronously and cancel the queued animation frame. */
  flush: () => void
  /** Discard any pending trailing call and cancel the queued animation frame. */
  cancel: () => void
}

/** Leading-plus-trailing `requestAnimationFrame` coalescer with synchronous JSDOM stub safety. */
export function createRafThrottle(run: () => void): RafThrottle {
  let rafId = 0
  let dirty = false

  const tick = () => {
    rafId = 0
    if (!dirty) return
    dirty = false
    run()
  }

  const schedule = () => {
    if (rafId !== 0) {
      dirty = true
      return
    }
    dirty = false
    run()
    if (typeof requestAnimationFrame === 'function') {
      const id = requestAnimationFrame(tick)
      // Real browsers always return id > 0; treating 0 as unscheduled keeps JSDOM stubs synchronous.
      rafId = id > 0 ? id : 0
    }
  }

  const flush = () => {
    if (rafId !== 0) {
      if (typeof cancelAnimationFrame === 'function') cancelAnimationFrame(rafId)
      rafId = 0
    }
    if (!dirty) return
    dirty = false
    run()
  }

  const cancel = () => {
    if (rafId !== 0) {
      if (typeof cancelAnimationFrame === 'function') cancelAnimationFrame(rafId)
      rafId = 0
    }
    dirty = false
  }

  return { schedule, flush, cancel }
}
