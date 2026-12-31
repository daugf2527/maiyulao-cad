import { useState } from 'react'
import type { LayerGroup } from '../../lib/types'

const NONE: ReadonlySet<string> = new Set()

export function useLayerVisibility(layers: LayerGroup[]) {
  const [hidden, setHidden] = useState<ReadonlySet<string>>(NONE)
  const hideExcept = (kept?: string) => setHidden(new Set(layers.map((l) => l.layer).filter((l) => l !== kept)))
  return {
    hidden,
    showAll: () => setHidden(NONE),
    hideAll: () => hideExcept(),
    showOnly: hideExcept,
    toggle: (layer: string) =>
      setHidden((current) => {
        const next = new Set(current)
        if (!next.delete(layer)) next.add(layer)
        return next
      }),
  }
}
