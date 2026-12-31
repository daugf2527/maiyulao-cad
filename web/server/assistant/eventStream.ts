import type { ChatEvent } from '../../shared/chat.ts'

/**
 * Sends what `work` tells, one event on each line. `left` is aborted when nobody reads any more: the page pressed Stop,
 * or is gone. An event that comes too late is dropped, because an error here could stop the whole helper.
 * Every `aliveEvery` milliseconds it sends an empty line.
 */
export function eventStream(work: (send: (event: ChatEvent) => void, left: AbortSignal) => Promise<void>, aliveEvery: number): ReadableStream<Uint8Array> {
  const left = new AbortController()
  const encoder = new TextEncoder()
  let isOpen = true
  const end = () => {
    isOpen = false
    left.abort()
  }
  return new ReadableStream<Uint8Array>({
    start: async (stream) => {
      const whileOpen = (act: () => void) => {
        if (!isOpen) return
        try {
          act()
        } catch {
          // The connection broke a moment ago, and nobody said so yet.
          end()
        }
      }
      const alive = setInterval(() => whileOpen(() => stream.enqueue(encoder.encode('\n'))), aliveEvery)
      try {
        await work((event) => whileOpen(() => stream.enqueue(encoder.encode(`${JSON.stringify(event)}\n`))), left.signal)
      } finally {
        clearInterval(alive)
        whileOpen(() => stream.close())
        end()
      }
    },
    cancel: end,
  })
}
