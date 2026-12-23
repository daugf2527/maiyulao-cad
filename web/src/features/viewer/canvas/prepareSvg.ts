import type { Theme } from '../../../lib/types'
import { softenColor } from './colors'

const ALLOWED = new Set([
  'svg', 'g', 'path', 'circle', 'ellipse', 'rect', 'line', 'polyline', 'polygon', 'text', 'tspan', 'defs',
  'clippath', 'pattern', 'lineargradient', 'radialgradient', 'stop', 'image', 'use', 'mask',
])
const THIN_LINE = 2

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
  const width = element.getAttribute('stroke-width')
  if (width && Number(width) <= THIN_LINE) element.setAttribute('vector-effect', 'non-scaling-stroke')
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
