import { useSyncExternalStore } from 'react'

const subscribe = (onChange: () => void) => {
  const timer = setInterval(onChange, 60_000)
  return () => clearInterval(timer)
}

/** Today, as `toDateString` gives it. The page may still be open tomorrow. */
export const useToday = () => useSyncExternalStore(subscribe, () => new Date().toDateString())
