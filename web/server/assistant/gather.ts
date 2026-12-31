import type { ChatEvent } from '../../shared/chat.ts'

/**
 * Words come in many tiny pieces. The page gets them together about every 50 ms, so it draws 20 times a second at most.
 * Everything else goes at once, after the words before it.
 */
export function gather(send: (event: ChatEvent) => void, every = 50) {
  let text = ''
  let timer: NodeJS.Timeout | undefined
  const flush = () => {
    clearTimeout(timer)
    timer = undefined
    if (text) send({ type: 'text', text })
    text = ''
  }
  return (event: ChatEvent) => {
    if (event.type === 'text') {
      text += event.text
      timer ??= setTimeout(flush, every)
      return
    }
    flush()
    send(event)
  }
}
