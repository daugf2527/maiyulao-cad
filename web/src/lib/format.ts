import type { Messages } from '../i18n/en.ts'
import type { Change, Units } from './types.ts'

const SHORT: Record<string, string> = {
  millimeters: 'mm', centimeters: 'cm', meters: 'm', kilometers: 'km', inches: 'in', feet: 'ft',
}

const number = (value: number, digits = 2) =>
  value.toLocaleString('en', { minimumFractionDigits: digits, maximumFractionDigits: digits })

export const count = (value: number) => value.toLocaleString('en')
/** For English only. Chinese has no plural. */
export const plural = (value: number, one: string, many = `${one}s`) => `${count(value)} ${value === 1 ? one : many}`

/** A size exactly as the drawing measures it, without rounding noise. */
export const size = (value: number, unit: string) => `${Number(value.toFixed(3))} ${unit}`

export const fileSize = (bytes: number) =>
  bytes < 1024 * 1024 ? `${Math.round(bytes / 1024)} KB` : `${number(bytes / 1024 / 1024, 1)} MB`

export const oneLine = (text: string) => text.replace(/\s+/g, ' ').trim()

export const changeKey = (change: Change) => `${change.status}-${change.handle}-${change.bbox?.join() ?? ''}`

const sentence = (text: string) => text.charAt(0).toUpperCase() + text.slice(1)

/** Looks a code from the CLI up in one part of the messages. The CLI may send codes we do not know yet. */
export const lookUp = <T>(part: Record<string, T>, code: string): T | undefined =>
  Object.hasOwn(part, code) ? part[code] : undefined

const short = (value: number) => value.toLocaleString('en', { maximumFractionDigits: 2 })
/** Below these, metres have too few digits to be of use. */
const SMALL = { length: 1, area: 0.1 }

/** Values that contain words, in one language. Get it from `useI18n()`. */
export function formatFor(t: Messages) {
  const unknown = t.units.unknown
  return {
    unitName: (name?: string) => SHORT[name?.toLowerCase() ?? ''] ?? unknown,

    /** Drawings without a known unit are shown in plain "units". We never guess metres. */
    length: (value: number, units?: Units) => {
      if (!units?.to_meters) return `${number(value)} ${unknown}`
      const metres = value * units.to_meters
      return metres > 0 && metres < SMALL.length ? `${short(metres * 1000)} mm` : `${number(metres)} m`
    },

    area: (value: number, units?: Units) => {
      if (!units?.to_meters) return `${number(value)} ${unknown}²`
      const metres = value * units.to_meters ** 2
      return metres > 0 && metres < SMALL.area ? `${short(metres * 1e6)} mm²` : `${number(metres)} m²`
    },

    entityName: (type: string) => lookUp(t.entities, type) ?? sentence(type.toLowerCase().replaceAll('_', ' ')),

    /** Reads the CLI's "text: '8000' -> '8500'". The wording comes from `diff_impl_opts` in `topology.rs`. */
    changeDetail: (detail: string): string => {
      const moved = /^(text|layer): '([^]*)' -> '([^]*)'$/.exec(detail)
      if (moved) return t.changes[moved[1] as 'text' | 'layer'](moved[2]!, moved[3]!)
      if (detail === 'geometry shifted/resized') return t.changes.shape
      const words = lookUp(t.changes, detail.replace(/ changed$/, ''))
      return typeof words === 'string' ? words : sentence(detail)
    },

    finding: (finding: { code: string; count: number; message: string }) =>
      lookUp<(n: number) => string>(t.findings, finding.code)?.(finding.count) ?? finding.message,
  }
}
export type Format = ReturnType<typeof formatFor>

/** About how many US dollars. Less than a cent is not nothing. */
export const dollars = (value: number) => (value < 0.01 ? '< $0.01' : `≈ $${value.toFixed(2)}`)
