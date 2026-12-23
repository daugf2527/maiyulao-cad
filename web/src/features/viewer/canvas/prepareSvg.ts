import type { Theme } from '../../../lib/types'

const ALLOWED = new Set([
  'svg', 'g', 'path', 'circle', 'ellipse', 'rect', 'line', 'polyline', 'polygon', 'text', 'tspan', 'defs',
  'clippath', 'pattern', 'lineargradient', 'radialgradient', 'stop', 'image', 'use', 'mask',
])
const THIN_LINE = 2

function toHsl(hex: string): [number, number, number] {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255) as [number, number, number]
  const max = Math.max(r, g, b)
  const min = Math.min(r, g, b)
  const l = (max + min) / 2
  const d = max - min
  if (d === 0) return [0, 0, l]
  const s = d / (1 - Math.abs(2 * l - 1))
  const h = max === r ? ((g - b) / d) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4
  return [(h * 60 + 360) % 360, s, l]
}

/** Keeps each CAD colour's hue, but brings neon colours into a range that is easy to read. */
export function softenColor(hex: string, theme: Theme): string {
  if (!/^#[0-9a-f]{6}$/i.test(hex)) return hex
  const [h, s, l] = toHsl(hex)
  if (s < 0.12) return hex
  const [low, high] = theme === 'dark' ? [0.62, 0.76] : [0.3, 0.42]
  const saturation = Math.min(s, theme === 'dark' ? 0.72 : 0.7)
  const lightness = Math.min(high, Math.max(low, l))
  return `hsl(${Math.round(h)} ${Math.round(saturation * 100)}% ${Math.round(lightness * 100)}%)`
}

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

export function layerColors(svg: SVGSVGElement): Map<string, string> {
  const colors = new Map<string, string>()
  for (const group of svg.querySelectorAll('g[data-layer]')) {
    const layer = group.getAttribute('data-layer') ?? ''
    if (colors.has(layer)) continue
    for (const child of group.querySelectorAll('[stroke],[fill]')) {
      const color = [child.getAttribute('stroke'), child.getAttribute('fill')].find((c) => c && c !== 'none')
      if (color) {
        colors.set(layer, color)
        break
      }
    }
  }
  return colors
}
