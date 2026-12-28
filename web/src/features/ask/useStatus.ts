import { useCallback, useEffect, useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { AiStatus } from '../../../shared/chat.ts'
import { queries } from '../../lib/queries.ts'
import { useChatNow } from './switching.ts'

const LAST = 'maiyulao-ai-status'

function lastReady(): AiStatus | undefined {
  try {
    const last: unknown = JSON.parse(localStorage.getItem(LAST) ?? 'null')
    return last && typeof last === 'object' && 'state' in last && last.state === 'ready' ? (last as AiStatus) : undefined
  } catch {
    return undefined
  }
}

/** What Antigravity told, in place of the line that only says that it is installed. */
function withAsked(all: AiStatus | undefined, asked: AiStatus | undefined): AiStatus | undefined {
  const found = asked?.programs?.find(({ id }) => id === 'agy')
  if (!all?.programs || !found) return all
  return { ...all, programs: all.programs.map((one) => (one.id === found.id ? found : one)) }
}

/**
 * Whether the AI can answer, and with which models. Asking takes a moment, so the bar first shows what was true the
 * last time (`isPlaceholderData`). Nothing may be sent before the real answer is there.
 *
 * Antigravity asks Google to know its state, so it is asked only when the person chose it, or `checks` it in the menu.
 */
export function useStatus({ enabled = true, checks = false } = {}) {
  const { data: settings } = useQuery(queries.aiSettings())
  const { program } = useChatNow()
  const isChosen = (program ?? settings?.program) === 'agy'
  const all = useQuery({ ...queries.assistant(), enabled, placeholderData: lastReady })
  const agy = useQuery({ ...queries.assistant('agy'), enabled: enabled && (checks || isChosen) })
  const data = useMemo(() => withAsked(all.data, agy.data), [all.data, agy.data])
  const { isPlaceholderData } = all
  useEffect(() => {
    if (!data || isPlaceholderData) return
    try {
      localStorage.setItem(LAST, JSON.stringify(data))
    } catch {
      // The browser keeps nothing. The next time only starts without it.
    }
  }, [data, isPlaceholderData])
  const wantsAgy = checks || isChosen
  const [askAll, askAgy] = [all.refetch, agy.refetch]
  const refetch = useCallback(() => void Promise.all([askAll(), wantsAgy && askAgy()]), [askAll, askAgy, wantsAgy])
  const error = all.error ?? (isChosen ? agy.error : null)
  return {
    data,
    error,
    isError: error !== null,
    isPlaceholderData,
    isFetching: all.isFetching || agy.isFetching,
    dataUpdatedAt: Math.max(all.dataUpdatedAt, agy.dataUpdatedAt),
    refetch,
  }
}
