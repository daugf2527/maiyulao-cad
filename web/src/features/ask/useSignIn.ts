import { useEffect, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import type { ProgramId, SignIn } from '../../../shared/chat.ts'
import { api, ApiError } from '../../lib/api.ts'
import { queries } from '../../lib/queries.ts'

export type SigningIn = {
  /** The sign-in that waits for the person in the browser. */
  way?: SignIn
  program?: ProgramId
  problem?: unknown
  start: (way: SignIn, program?: ProgramId) => void
  cancel: () => void
}

/** The sign-in of the AI program itself. The sidebar and the chat show the same one, and another drawing does not end it. */
export function useSignIn(): SigningIn {
  const client = useQueryClient()
  const running = useRef<AbortController>(undefined)
  const [now, setNow] = useState<Pick<SigningIn, 'way' | 'program' | 'problem'>>({})
  useEffect(() => () => running.current?.abort(), [])
  const cancel = () => {
    running.current?.abort()
    setNow({})
  }
  const start = async (way: SignIn, program?: ProgramId) => {
    running.current?.abort()
    const stop = new AbortController()
    running.current = stop
    setNow({ way, ...(program && { program }) })
    // The person may have used the terminal instead, and then nobody finishes the page in the browser.
    const { queryKey } = queries.assistant(program === 'agy' ? program : undefined)
    const state = () => {
      const data = client.getQueryData(queryKey)
      return program ? data?.programs?.find(({ id }) => id === program)?.state ?? data?.state : data?.state
    }
    const wasSignedOut = state() === 'signed-out'
    const unsubscribe = client.getQueryCache().subscribe(() => {
      if (wasSignedOut && state() === 'ready' && running.current === stop && !stop.signal.aborted) cancel()
    })
    try {
      await api.signIn(way, stop.signal, program)
      // So the page does not say "signed out" for a moment.
      await client.refetchQueries(queries.assistant())
      if (!stop.signal.aborted) setNow({})
    } catch (problem) {
      if (problem instanceof ApiError) problem.program = program
      if (!stop.signal.aborted) setNow({ problem, ...(program && { program }) })
    } finally {
      unsubscribe()
    }
  }
  return { ...now, start: (way, program) => void start(way, program), cancel }
}
