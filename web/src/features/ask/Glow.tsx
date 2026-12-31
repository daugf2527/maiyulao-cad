import { useEffect, useRef } from 'react'
import { drawLight } from './light'

type Props = {
  on: boolean
  /** Without it the light stands still, so a bar that nobody uses costs nothing. */
  moving: boolean
  /** Every change of this text makes the light jump up a little. */
  text: string
}

/** The light in the bar at the highest effort. It flows like water behind ribbed glass, and answers to the keys. */
export function Glow({ on, moving, text }: Props) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const push = useRef(0)
  const clock = useRef(7)
  useEffect(() => {
    push.current = Math.min(1, push.current + 0.3)
  }, [text])

  useEffect(() => {
    const element = canvas.current
    if (!on || !element) return
    const draw = () => drawLight(element, clock.current, push.current)
    const size = new ResizeObserver(([entry]) => {
      const { width, height } = entry!.contentRect
      const sharp = Math.min(2, window.devicePixelRatio)
      element.width = Math.round(width * sharp)
      element.height = Math.round(height * sharp)
      draw()
    })
    size.observe(element)
    let frame = 0
    if (moving && !window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      let last = performance.now()
      const step = (now: number) => {
        const passed = Math.min(0.05, (now - last) / 1000)
        last = now
        clock.current += passed * (1 + push.current * 1.5)
        push.current *= Math.exp(-passed * 2.6)
        draw()
        frame = requestAnimationFrame(step)
      }
      frame = requestAnimationFrame(step)
    }
    return () => {
      size.disconnect()
      cancelAnimationFrame(frame)
    }
  }, [on, moving])

  return <canvas ref={canvas} className="prompt-glow" data-on={on ? '' : undefined} aria-hidden="true" />
}
