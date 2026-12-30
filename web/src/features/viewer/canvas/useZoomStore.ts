import { useSyncExternalStore } from 'react'

export type ZoomStore = {
  get: () => number
  set: (percent: number) => void
  subscribe: (listener: () => void) => () => void
}

/** External store for zoom readout so wheel-zoom updates `ZoomBar` without re-rendering `Workspace`. */
export function createZoomStore(initial = 100): ZoomStore {
  let value = initial
  const listeners = new Set<() => void>()
  return {
    get: () => value,
    set: (next: number) => {
      if (next === value) return
      value = next
      for (const listener of listeners) listener()
    },
    subscribe: (listener: () => void) => {
      listeners.add(listener)
      return () => { listeners.delete(listener) }
    },
  }
}

export const useZoomValue = (store: ZoomStore) => useSyncExternalStore(store.subscribe, store.get, store.get)
