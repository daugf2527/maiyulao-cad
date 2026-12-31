import { useState } from 'react'

type Limits = { initial: number; min: number; max: number }

export type PanelSize = Limits & { size: number; resize: (size: number) => void }

/** The size of a panel in pixels. The browser remembers it. */
export function usePanelSize(name: string, { initial, min, max }: Limits): PanelSize {
  const key = `maiyulao-${name}`
  const clamp = (size: number) => Math.round(Math.max(min, Math.min(max, size)))
  const [size, setSize] = useState(() => clamp(Number(localStorage.getItem(key)) || initial))
  const resize = (next: number) => {
    localStorage.setItem(key, String(clamp(next)))
    setSize(clamp(next))
  }
  return { initial, min, max, size, resize }
}
