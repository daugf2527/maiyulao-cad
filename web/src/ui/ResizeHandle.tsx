import { useRef, useState, type KeyboardEvent, type PointerEvent } from 'react'
import { useI18n } from '../i18n/useI18n'
import { tip } from './tip'
import type { PanelSize } from './usePanelSize'

/** The panel edge that holds the handle. Pulling the handle outwards makes the panel larger. */
type Edge = 'left' | 'right' | 'top'

const PLACE: Record<Edge, string> = {
  left: 'inset-y-0 -left-1 w-2 cursor-col-resize',
  right: 'inset-y-0 -right-1 w-2 cursor-col-resize',
  top: 'inset-x-0 -top-1.5 h-3 cursor-row-resize',
}
/** What each arrow key does, in the direction the edge moves. */
const KEYS: Record<Edge, Record<string, number>> = {
  left: { ArrowLeft: 1, ArrowRight: -1 },
  right: { ArrowRight: 1, ArrowLeft: -1 },
  top: { ArrowUp: 1, ArrowDown: -1 },
}
const KEY_STEP = 16

export function ResizeHandle({ label, edge, panel, className = '' }: {
  label: string
  edge: Edge
  panel: PanelSize
  className?: string
}) {
  const { t } = useI18n()
  const start = useRef<{ at: number; size: number } | null>(null)
  const [dragging, setDragging] = useState(false)
  const along = (event: PointerEvent) =>
    edge === 'top' ? -event.clientY : edge === 'left' ? -event.clientX : event.clientX

  /** Tells the glow where the pointer is. This skips React, because it runs on every move. */
  const moveGlow = (event: PointerEvent<HTMLElement>) => {
    const box = event.currentTarget.getBoundingClientRect()
    const at = edge === 'top' ? event.clientX - box.left : event.clientY - box.top
    event.currentTarget.style.setProperty('--glow-at', `${at}px`)
  }

  const onKeyDown = (event: KeyboardEvent) => {
    const step = KEYS[edge][event.key]
    if (!step) return
    event.preventDefault()
    panel.resize(panel.size + step * KEY_STEP)
  }

  return (
    <div
      role="separator"
      tabIndex={0}
      aria-label={label}
      aria-orientation={edge === 'top' ? 'horizontal' : 'vertical'}
      aria-valuenow={panel.size}
      aria-valuemin={panel.min}
      aria-valuemax={panel.max}
      {...tip(t.common.resizeHint)}
      data-dragging={dragging || undefined}
      className={`resize-handle absolute z-10 touch-none outline-none select-none ${PLACE[edge]} ${className}`}
      onPointerEnter={moveGlow}
      onPointerDown={(event) => {
        event.currentTarget.setPointerCapture(event.pointerId)
        start.current = { at: along(event), size: panel.size }
        setDragging(true)
      }}
      onPointerMove={(event) => {
        moveGlow(event)
        if (start.current) panel.resize(start.current.size + along(event) - start.current.at)
      }}
      onLostPointerCapture={() => {
        start.current = null
        setDragging(false)
      }}
      onDoubleClick={() => panel.resize(panel.initial)}
      onKeyDown={onKeyDown}
    />
  )
}
