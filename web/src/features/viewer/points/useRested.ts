import { useEffect, useState } from 'react'

/** The newest value that has not changed for a moment. Without a delay it is always the newest one. */
export function useRested<T>(value: T, delay: number): T {
  const [rested, setRested] = useState(value)
  useEffect(() => {
    if (delay === 0) return undefined
    const timer = window.setTimeout(() => setRested(value), delay)
    return () => clearTimeout(timer)
  }, [value, delay])
  return delay === 0 ? value : rested
}
