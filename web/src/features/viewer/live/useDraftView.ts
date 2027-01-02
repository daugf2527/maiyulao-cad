import { useEffect, useEffectEvent, useRef } from 'react'
import type { Box } from '../../../../shared/types.ts'

type Options = {
  /** The draft of the AI, or nothing. */
  id?: string
  box: Box | null
  isDrawing: boolean
  /** The person is in the middle of something, such as a measurement. */
  isBusy: boolean
  follow: (box: Box) => void
  /** How often the person moved the view. */
  moves: () => number
  /** How much of the screen a place takes, or null when it is not all in view. */
  shareOf: (box: Box) => number | null
}

/** The first few steps tell where it will be, so the view does not start with one short line. */
const FIRST_MS = 500
/** A place that grows does not move the view with every step. */
const AGAIN_MS = 1000
/** Smaller than this part of the screen, nobody can see what is drawn. */
const SMALL = 0.15

/** The view goes to what the AI draws, and lets go for good as soon as the person moves it or does something in the drawing. */
export function useDraftView({ id, box, isDrawing, isBusy, follow, moves, shareOf }: Options) {
  const led = useRef<{ id: string; moves: number | null; next: number; isFirst: boolean } | null>(null)
  const go = useEffectEvent(() => {
    const now = led.current
    if (!now || !box || now.moves !== moves()) return
    const share = shareOf(box)
    if (share === null || (now.isFirst && share < SMALL)) follow(box)
    now.isFirst = false
    now.next = performance.now() + AGAIN_MS
  })
  const begin = useEffectEvent((next: string) => {
    if (led.current?.id !== next) led.current = { id: next, moves: moves(), next: performance.now() + FIRST_MS, isFirst: true }
  })
  const place = box?.join()
  useEffect(() => {
    if (id === undefined || place === undefined) return
    begin(id)
    const timer = setTimeout(go, isDrawing ? Math.max(0, led.current!.next - performance.now()) : 0)
    return () => clearTimeout(timer)
  }, [id, place, isDrawing])
  useEffect(() => {
    if (isBusy && led.current) led.current.moves = null
  }, [isBusy, id, place])

  /** The person wants to see it again, and from then on the view follows as before. */
  return () => {
    if (!box || id === undefined) return
    follow(box)
    led.current = { id, moves: moves(), next: performance.now() + AGAIN_MS, isFirst: false }
  }
}
