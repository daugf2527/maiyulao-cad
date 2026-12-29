import { useEffect } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { AiStatus } from '../../../shared/chat.ts'
import { queries } from '../../lib/queries.ts'

const LAST = 'maiyulao-ai-status'

function lastReady(): AiStatus | undefined {
  try {
    const last: unknown = JSON.parse(localStorage.getItem(LAST) ?? 'null')
    return last && typeof last === 'object' && 'state' in last && last.state === 'ready' ? (last as AiStatus) : undefined
  } catch {
    return undefined
  }
}

/**
 * Whether the AI can answer, and with which models. Asking takes a moment, so the bar first shows what was true the
 * last time (`isPlaceholderData`). Nothing may be sent before the real answer is there.
 */
export function useStatus({ enabled = true } = {}) {
  const status = useQuery({ ...queries.assistant(), enabled, placeholderData: lastReady })
  const { data, isPlaceholderData } = status
  useEffect(() => {
    if (!data || isPlaceholderData) return
    try {
      localStorage.setItem(LAST, JSON.stringify(data))
    } catch {
      // The browser keeps nothing. The next time only starts without it.
    }
  }, [data, isPlaceholderData])
  return status
}
