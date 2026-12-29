import { useEffect, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import type { SignIn } from '../../../shared/chat.ts'
import { api } from '../../lib/api.ts'
import { queries } from '../../lib/queries.ts'

export type SigningIn = {
  /** The sign-in that waits for the person in the browser. */
  way?: SignIn
  problem?: unknown
  start: (way: SignIn) => void
  cancel: () => void
}

/** The sign-in of the AI program itself. The sidebar and the chat show the same one, and another drawing does not end it. */
export function useSignIn(): SigningIn {
  const client = useQueryClient()
  const { queryKey } = queries.assistant()
  const running = useRef<AbortController>(undefined)
  const [now, setNow] = useState<Pick<SigningIn, 'way' | 'problem'>>({})
  useEffect(() => () => running.current?.abort(), [])
  const cancel = () => {
    running.current?.abort()
    setNow({})
  }
  const start = async (way: SignIn) => {
    running.current?.abort()
    const stop = new AbortController()
    running.current = stop
    setNow({ way })
    // The person may have used the terminal instead, and then nobody finishes the page in the browser.
    const state = () => client.getQueryData(queryKey)?.state
    const wasSignedOut = state() === 'signed-out'
    const unsubscribe = client.getQueryCache().subscribe(() => {
      if (wasSignedOut && state() === 'ready' && running.current === stop && !stop.signal.aborted) cancel()
    })
    try {
      await api.signIn(way, stop.signal)
      // So the page does not say "signed out" for a moment.
      await client.refetchQueries(queries.assistant())
      if (!stop.signal.aborted) setNow({})
    } catch (problem) {
      if (!stop.signal.aborted) setNow({ problem })
    } finally {
      unsubscribe()
    }
  }
  return { ...now, start: (way) => void start(way), cancel }
}
