import { useEffect, useState } from 'react'

const STAY_MS = 4000

/** Shows one example after the other in the empty question. Null while there is nothing to show. */
export function useExample(examples: string[], shown: boolean): string | null {
  const [turn, setTurn] = useState(0)
  useEffect(() => {
    // Words that change by themselves disturb some people. They still see the first one.
    if (!shown || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
    const timer = setInterval(() => setTurn((now) => now + 1), STAY_MS)
    return () => clearInterval(timer)
  }, [shown])
  return shown ? (examples[turn % examples.length] ?? null) : null
}
