import { zoomAt, type Size, type View } from './view.ts'

/** How much a long way zooms out on its way. People in the study below liked 1.4 best on maps. A drawing is smaller, so it is calmer here. */
const RHO = 0.9
const MIN_MS = 350
const MAX_MS = 1200
const MS_PER_STEP = 600

/** How many parts of the way are looked at to see what comes past. */
const PARTS = 20
/** A picture that is shown this much bigger than it was painted starts to look soft. */
const SOFT = 1.35
/** On the way out, a picture with this much more in it saves painting a new one for every frame. */
const AHEAD = 3

const easeInOut = (t: number) => (t < 0.5 ? 4 * t ** 3 : 1 - (-2 * t + 2) ** 3 / 2)

export type Glide = {
  duration: number
  at: (ms: number) => View
  to: View
  /** The next picture to paint for a view on the way, or nothing while the painted one is still good. */
  pictureFor: (view: View, painted: View) => View | undefined
}

/**
 * The way from one view to another, as a camera would go: it zooms out a little when the way is long, so the person sees
 * where they are going. From "Smooth and efficient zooming and panning" by van Wijk and Nuij, 2003.
 */
export function glideTo(from: View, to: View, screen: Size): Glide {
  const middle = (view: View) => ({ x: view.x + screen.width / 2 / view.k, y: view.y + screen.height / 2 / view.k, w: screen.width / view.k })
  const [a, b] = [middle(from), middle(to)]
  const [dx, dy] = [b.x - a.x, b.y - a.y]
  const far = Math.hypot(dx, dy)
  // How far along the way (0 to 1) and how wide the view is, at a place s of the path.
  let length = Math.log(b.w / a.w) / RHO
  let place = (s: number) => ({ along: length === 0 ? 1 : s / length, w: a.w * Math.exp(RHO * s) })
  if (far > a.w * 1e-6) {
    const angle = (w: number, sign: number) => {
      const c = (b.w ** 2 - a.w ** 2 + sign * RHO ** 4 * far ** 2) / (2 * w * RHO ** 2 * far)
      return -Math.asinh(c)
    }
    const [r0, r1] = [angle(a.w, 1), angle(b.w, -1)]
    length = (r1 - r0) / RHO
    place = (s) => ({
      along: (a.w / (RHO ** 2 * far)) * (Math.cosh(r0) * Math.tanh(RHO * s + r0) - Math.sinh(r0)),
      w: (a.w * Math.cosh(r0)) / Math.cosh(RHO * s + r0),
    })
  }
  const duration = Math.min(MAX_MS, Math.max(MIN_MS, Math.abs(length) * MS_PER_STEP))
  const on = (part: number): View => {
    const { along, w } = place(part * length)
    const k = screen.width / w
    return { k, x: a.x + dx * along - w / 2, y: a.y + dy * along - screen.height / 2 / k }
  }
  const stops = Array.from({ length: PARTS + 1 }, (_, i) => (i === PARTS ? to : on(i / PARTS)))
  /** How far along the way each view from `at` is, from 0 to 1. */
  const parts = new WeakMap<View, number>([[from, 0], [to, 1]])
  const at = (ms: number) => {
    if (ms >= duration) return to
    if (ms <= 0) return from
    const part = easeInOut(ms / duration)
    const view = on(part)
    parts.set(view, part)
    return view
  }
  /** Has this view in it and what comes past next, as far as that does not make it too small. */
  const ahead = (view: View) => {
    let all = view
    for (const stop of stops.slice(Math.floor((parts.get(view) ?? 1) * PARTS) + 1)) {
      const more = around(all, stop, screen)
      if (all !== view && more.k < view.k / AHEAD) break
      all = more
    }
    // A little more, for the moments between the stops.
    return all === view ? view : zoomAt(all, { x: screen.width / 2, y: screen.height / 2 }, 0.96, [0, Infinity])
  }
  return {
    duration,
    to,
    at,
    pictureFor: (view, painted) => {
      const whole = around(view, painted, screen).k > painted.k * (1 - 1e-6)
      if (whole && view.k <= painted.k * SOFT) return undefined
      const next = ahead(view)
      return !whole || next.k > painted.k * SOFT ? next : undefined
    },
  }
}

/** The view that has both views in it. */
function around(a: View, b: View, screen: Size): View {
  const x = Math.min(a.x, b.x)
  const y = Math.min(a.y, b.y)
  const width = Math.max(a.x + screen.width / a.k, b.x + screen.width / b.k) - x
  const height = Math.max(a.y + screen.height / a.k, b.y + screen.height / b.k) - y
  const k = Math.min(screen.width / width, screen.height / height)
  return { k, x: x + width / 2 - screen.width / 2 / k, y: y + height / 2 - screen.height / 2 / k }
}
