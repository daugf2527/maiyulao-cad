import type { Theme } from './types.ts'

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

const BASIC = ['#ff0000', '#ffff00', '#00ff00', '#00ffff', '#0000ff', '#ff00ff']
const GREYS = ['#3a3a3a', '#606060', '#888888', '#acacac', '#d6d6d6', '#ffffff']
/** How bright each pair of shades is. Every second shade is half as strong. */
const BRIGHTNESS = [1, 0.8, 0.6, 0.5, 0.3]

const toHex = (value: number) => Math.trunc(value).toString(16).padStart(2, '0')

/** AutoCAD's colour numbers: 1 to 7 are fixed, 10 to 249 go round the colour wheel, and 250 to 255 are greys. */
export function aciHex(index: number): string | null {
  if (index >= 1 && index <= 6) return BASIC[index - 1]!
  if (index >= 250 && index <= 255) return GREYS[index - 250]!
  if (index === 8 || index === 9) return index === 8 ? '#808080' : '#c0c0c0'
  if (index < 10 || index > 249) return null
  const hue = (Math.floor(index / 10) - 1) * 15
  const bright = BRIGHTNESS[Math.floor((index % 10) / 2)]!
  const strength = index % 2 === 0 ? 1 : 0.5
  const channel = (n: number) => {
    const k = (n + hue / 60) % 6
    const value = bright * (1 - strength * Math.max(0, Math.min(k, 4 - k, 1)))
    return toHex(value * 255)
  }
  return `#${channel(5)}${channel(3)}${channel(1)}`
}

/** Colour 7 is dark on white and light on black. */
const SEVEN = { dark: '#e8ecf2', light: '#161b22' }
/** The least light a line needs on black, and the most it may have on white. */
const LIGHT_LIMIT = { dark: 0.16, light: 0.56 }

const brightness = (channels: number[]) => {
  const [r, g, b] = channels.map((value) => (value <= 10.31475 ? value / 3294.6 : ((value / 255 + 0.055) / 1.055) ** 2.4))
  return 0.2126 * r! + 0.7152 * g! + 0.0722 * b!
}

/** Mixes in white on a dark page, or black on a light one, until the colour is easy to see. This is `wcag_brighten` and its partner in render.rs. */
function readable(hex: string, theme: Theme): string {
  const channels = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16))
  const limit = LIGHT_LIMIT[theme]
  const fits = (light: number) => (theme === 'dark' ? light >= limit : light <= limit)
  if (fits(brightness(channels))) return hex
  const end = theme === 'dark' ? 255 : 0
  let [low, high] = [0, 1]
  for (let i = 0; i < 10; i += 1) {
    const share = (low + high) / 2
    if (fits(brightness(channels.map((value) => value + (end - value) * share)))) high = share
    else low = share
  }
  return `#${channels.map((value) => toHex(value + (end - value) * high + 0.5)).join('')}`
}

/** AutoCAD's palette as it is in the file, for choosing a colour. */
export const paletteColor = (index: number, theme: Theme) => aciHex(index) ?? SEVEN[theme]

/** The colour of a colour number on the page, the same as in the CLI's picture, so nothing changes when that arrives. */
export function aciColor(index: number, theme: Theme): string {
  const hex = aciHex(index)
  return softenColor(hex ? readable(hex, theme) : SEVEN[theme], theme)
}
