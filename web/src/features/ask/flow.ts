const FLIGHT_MS = 620
const GROWING = 'growing'
const GROW = { duration: 340, easing: 'cubic-bezier(0.32, 0.72, 0, 1)' }

const isStill = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches
/** Leaves quickly and lands softly. */
const ease = (t: number) => (t < 0.2 ? 6.4 * t * t : 1 - (0.744 * (1 - t) ** 3.4) / 0.8 ** 3.4)

/** What is in the air now, by the element it becomes. */
const flying = new Map<Element, { copy: HTMLElement; land: () => void }>()

/** Where the person sees the element, also when it is still on its way. */
export const seenAt = (element: Element) => (flying.get(element)?.copy ?? element).getBoundingClientRect()

/**
 * Moves an element from where something else was. A copy flies above the page, because the panels cut off what leaves
 * them. It aims again at every frame: the panel it goes to may still be opening.
 */
export function fly(from: DOMRect, target: HTMLElement) {
  if (isStill() || from.width === 0) return
  for (const { land } of flying.values()) land()
  start(from, target)
}
export function flyToo(from: DOMRect, target: HTMLElement) {
  if (!isStill()) start(from, target)
}

function start(from: DOMRect, target: HTMLElement) {
  const copy = target.cloneNode(true) as HTMLElement
  copy.inert = true
  copy.setAttribute('aria-hidden', 'true')
  Object.assign(copy.style, {
    position: 'fixed', left: '0', top: '0', margin: '0', maxWidth: 'none', zIndex: '60', pointerEvents: 'none', overflow: 'clip', boxShadow: 'var(--shadow-float)', animation: 'none',
  })
  document.body.append(copy)
  // Not hidden, because the keyboard may already be in it.
  target.style.opacity = '0'
  let frame = 0
  const land = () => {
    cancelAnimationFrame(frame)
    copy.remove()
    target.style.opacity = ''
    flying.delete(target)
  }
  // A copied canvas is empty, so the light in the bar is copied at every frame.
  const canvases = copy.querySelectorAll('canvas')
  const copyLight = (light: HTMLCanvasElement, index: number) => {
    const to = canvases[index]
    if (!to || light.width === 0) return
    to.width = light.width
    to.height = light.height
    to.getContext('2d')?.drawImage(light, 0, 0)
  }
  let begin: number | undefined
  const step = (time: number) => {
    begin ??= time
    const t = Math.min(1, (time - begin) / FLIGHT_MS)
    const to = target.getBoundingClientRect()
    if (t === 1 || to.width === 0) {
      land()
      return
    }
    target.querySelectorAll('canvas').forEach(copyLight)
    const part = ease(t)
    const between = (a: number, b: number) => a + (b - a) * part
    // It rises a little on its way, like something thrown.
    const lift = Math.min(70, Math.abs(to.left - from.left) * 0.14) * Math.sin(Math.PI * part)
    copy.style.width = `${between(from.width, to.width)}px`
    copy.style.height = `${between(from.height, to.height)}px`
    copy.style.transform = `translate(${between(from.left, to.left)}px, ${between(from.top, to.top) - lift}px)`
    frame = requestAnimationFrame(step)
  }
  flying.set(target, { copy, land })
  step(performance.now())
}

/** From its old size to the new one, in its place. */
export function grow(from: DOMRect, target: HTMLElement) {
  if (isStill() || from.width === 0) return
  // One that still runs would give the wrong size to grow to.
  for (const animation of target.getAnimations()) if (animation.id === GROWING) animation.cancel()
  const { width, height } = target.getBoundingClientRect()
  const growing = target.animate(
    [
      { width: `${from.width}px`, height: `${from.height}px`, overflow: 'clip' },
      { width: `${width}px`, height: `${height}px`, overflow: 'clip' },
    ],
    GROW,
  )
  growing.id = GROWING
}
