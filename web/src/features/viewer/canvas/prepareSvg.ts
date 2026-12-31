import { LINE_WEIGHTS } from '../../../../shared/types.ts'
import { ApiError } from '../../../lib/api.ts'
import { softenColor } from '../../../lib/colors.ts'
import type { Theme } from '../../../lib/types.ts'

const SVG = 'http://www.w3.org/2000/svg'
/** Every element that the CLI draws with (`svg_labels.rs`). Anything else is removed. */
const ELEMENTS = new Set(['svg', 'defs', 'clipPath', 'g', 'path', 'circle', 'rect', 'text'])

const ID = '[\\w-]+'
const ANY = /^/
const COLOR = /^(none|#[0-9a-f]{3,8})$/i
/** The same for its attributes, with the values that each one may have. None of them can run code or load something. */
const ATTRIBUTES = new Map<string, RegExp>([
  ...[
    'xmlns', 'viewBox', 'width', 'height', 'x', 'y', 'cx', 'cy', 'r', 'd', 'transform', 'data-layer', 'xml:space',
    'fill-rule', 'fill-opacity', 'clip-rule', 'stroke-width', 'stroke-opacity', 'stroke-dasharray', 'stroke-linecap', 'stroke-linejoin',
    'font-size', 'font-family', 'text-anchor', 'text-decoration', 'textLength', 'lengthAdjust',
  ].map((name): [string, RegExp] => [name, ANY]),
  ['id', new RegExp(`^${ID}$`)],
  ['clip-path', new RegExp(`^url\\(#${ID}\\)$`)],
  ['fill', COLOR],
  ['stroke', COLOR],
])

const THIN_LINE = 2
/** How wide the CLI draws the default line weight, 0.25 mm, and so every other one (`effective_lw_mul` in render.rs). */
const DEFAULT_WIDTH = 0.95
const WEIGHT_WIDTHS = new Set(LINE_WEIGHTS.map((weight) => Number(((weight / 25) * DEFAULT_WIDTH).toFixed(2))))
/** A wide polyline has a real width in the drawing. That one grows with the zoom and is never hidden, unlike a line weight. */
const isLineWeight = (width: number) => width <= DEFAULT_WIDTH || WEIGHT_WIDTHS.has(width)

function cleanElement(element: Element, theme: Theme) {
  for (const { name, value } of [...element.attributes]) {
    if (!ATTRIBUTES.get(name)?.test(value)) element.removeAttribute(name)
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
 * file, so only what the CLI itself draws with is kept.
 */
export function prepareSvg(source: string, theme: Theme): SVGSVGElement {
  const parsed = new DOMParser().parseFromString(source, 'image/svg+xml')
  const root = parsed.documentElement
  // Some browsers show what they could read of a broken file, with this element in it.
  const isBroken = parsed.getElementsByTagNameNS('*', 'parsererror').length > 0
  if (isBroken || root.localName !== 'svg' || root.namespaceURI !== SVG) {
    throw new ApiError('BAD_PICTURE', 'The drawing could not be shown.')
  }
  // The first shape is the CLI's own page background. Our canvas already has one.
  const first = root.firstElementChild?.localName === 'defs' ? root.children[1] : root.firstElementChild
  if (first?.localName === 'rect') first.remove()
  for (const element of [root, ...root.querySelectorAll('*')]) {
    if (element.namespaceURI === SVG && ELEMENTS.has(element.localName)) cleanElement(element, theme)
    else element.remove()
  }
  const svg = document.importNode(root, true) as unknown as SVGSVGElement
  svg.setAttribute('preserveAspectRatio', 'none')
  svg.setAttribute('aria-hidden', 'true')
  return svg
}
