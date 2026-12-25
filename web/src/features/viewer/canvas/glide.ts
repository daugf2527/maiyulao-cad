import { zoomAt, type Size, type View } from './view.ts'

/** How much a long way zooms out on its way. People in the study below liked 1.4 best on maps. A drawing is smaller, so it is calmer here. */
const RHO = 0.9
const MIN_MS = 350
const MAX_MS = 1200
const MS_PER_STEP = 600

const easeInOut = (t: number) => (t < 0.5 ? 4 * t ** 3 : 1 - (-2 * t + 2) ** 3 / 2)

export type Glide = {
  duration: number
  at: (ms: number) => View
  to: View
  /** Has everything in sight that comes past. */
  wide: View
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
  const seen = Array.from({ length: 21 }, (_, i) => on(i / 20)).reduce((all, view) => around(all, view, screen), around(from, to, screen))
  return {
    duration,
    to,
    // A little more, for the moments between those.
    wide: zoomAt(seen, { x: screen.width / 2, y: screen.height / 2 }, 0.96, [0, Infinity]),
    at: (ms) => (ms >= duration ? to : ms <= 0 ? from : on(easeInOut(ms / duration))),
  }
}

/** The view that has both views in it. */
export function around(a: View, b: View, screen: Size): View {
  const x = Math.min(a.x, b.x)
  const y = Math.min(a.y, b.y)
  const width = Math.max(a.x + screen.width / a.k, b.x + screen.width / b.k) - x
  const height = Math.max(a.y + screen.height / a.k, b.y + screen.height / b.k) - y
  const k = Math.min(screen.width / width, screen.height / height)
  return { k, x: x + width / 2 - screen.width / 2 / k, y: y + height / 2 - screen.height / 2 / k }
}
