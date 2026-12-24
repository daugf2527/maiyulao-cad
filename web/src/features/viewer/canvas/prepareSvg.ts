import { LINE_WEIGHTS } from '../../../../shared/types'
import { softenColor } from '../../../lib/colors'
import type { Theme } from '../../../lib/types'

const ALLOWED = new Set([
  'svg', 'g', 'path', 'circle', 'ellipse', 'rect', 'line', 'polyline', 'polygon', 'text', 'tspan', 'defs',
  'clippath', 'pattern', 'lineargradient', 'radialgradient', 'stop', 'image', 'use', 'mask',
])
const THIN_LINE = 2

/** How wide the CLI draws the default line weight, 0.25 mm, and so every other one (`effective_lw_mul` in render.rs). */
const DEFAULT_WIDTH = 0.95
const WEIGHT_WIDTHS = new Set(LINE_WEIGHTS.map((weight) => Number(((weight / 25) * DEFAULT_WIDTH).toFixed(2))))
/** A wide polyline has a real width in the drawing. That one grows with the zoom and is never hidden, unlike a line weight. */
const isLineWeight = (width: number) => width <= DEFAULT_WIDTH || WEIGHT_WIDTHS.has(width)

const isLocalRef = (value: string) => value.startsWith('#') || /^data:image\/(png|jpeg|gif|webp);/i.test(value)

function cleanElement(element: Element, theme: Theme) {
  for (const { name, value } of [...element.attributes]) {
    const key = name.toLowerCase()
    const isLink = key === 'href' || key === 'xlink:href'
    if (key.startsWith('on') || key === 'style' || (isLink && !isLocalRef(value))) element.removeAttribute(name)
  }
  for (const key of ['fill', 'stroke']) {
    const color = element.getAttribute(key)
    if (color) element.setAttribute(key, softenColor(color, theme))
  }
  const width = Number(element.getAttribute('stroke-width'))
  if (width === 0) return
  if (isLineWeight(width)) element.setAttribute('class', 'line-weight')
  if (isLineWeight(width) || width <= THIN_LINE) element.setAttribute('vector-effect', 'non-scaling-stroke')
}

/**
 * Turns the CLI's SVG text into a safe element. Text in it comes from the user's
 * file, so anything that could run code or load something from the web is removed.
 */
export function prepareSvg(source: string, theme: Theme): SVGSVGElement {
  const parsed = new DOMParser().parseFromString(source, 'image/svg+xml').documentElement
  if (parsed.localName !== 'svg') throw new Error('The drawing could not be shown.')
  // The first shape is the CLI's own page background. Our canvas already has one.
  const first = parsed.firstElementChild?.localName === 'defs' ? parsed.children[1] : parsed.firstElementChild
  if (first?.localName === 'rect') first.remove()
  for (const element of [...parsed.querySelectorAll('*')]) {
    if (ALLOWED.has(element.localName.toLowerCase())) cleanElement(element, theme)
    else element.remove()
  }
  const svg = document.importNode(parsed, true) as unknown as SVGSVGElement
  svg.setAttribute('preserveAspectRatio', 'none')
  svg.setAttribute('aria-hidden', 'true')
  return svg
}
