import type { Messages } from '../i18n/en.ts'
import type { Change, DimIssue, Units } from './types.ts'

const SHORT: Record<string, string> = {
  millimeters: 'mm', centimeters: 'cm', meters: 'm', kilometers: 'km', inches: 'in', feet: 'ft',
}
const MISSING = '—'

const hasNumber = (value: number | null | undefined): value is number =>
  typeof value === 'number' && Number.isFinite(value)

const number = (value: number, digits = 2) =>
  value.toLocaleString('en', { minimumFractionDigits: digits, maximumFractionDigits: digits })

export const count = (value: number | null | undefined) => (hasNumber(value) ? value.toLocaleString('en') : MISSING)
/** For English only. Chinese has no plural. */
export const plural = (value: number, one: string, many = `${one}s`) => `${count(value)} ${value === 1 ? one : many}`

/** The most fraction digits that `toFixed` and `Intl.NumberFormat` take (ECMA-262, ECMA-402). */
const MAX_FRACTION_DIGITS = 100

/**
 * Fraction digits of the shortest text that reads back as this very number (ECMA-262 `Number::toString`).
 * That is the precision the value came with, whatever the drawing's unit, so nothing true is rounded away.
 */
const decimals = (value: number) => {
  const [mantissa = '', exponent = '0'] = Math.abs(value).toString().split('e')
  const fraction = mantissa.split('.')[1]?.length ?? 0
  return Math.min(MAX_FRACTION_DIGITS, Math.max(0, fraction - Number(exponent)))
}

/** Plain digits, never `1e-7`, with no thousands separator, as sizes are written on drawings. */
const plain = (value: number) =>
  value.toLocaleString('en', { useGrouping: false, maximumFractionDigits: decimals(value) })

/**
 * `a - b` without binary noise. The exact difference of two decimals has no more fraction digits than either of them,
 * so rounding to that many removes only the float64 error (8000 − 7999.99 is 0.01, not 0.010000000000218).
 */
const difference = (a: number, b: number) => Number((a - b).toFixed(Math.max(decimals(a), decimals(b))))

/** A size exactly as the drawing measures it: all the digits it has and none it does not, in any unit. */
export const size = (value: number | null | undefined, unit: string) =>
  hasNumber(value) ? `${plain(value)} ${unit}` : MISSING

export const fileSize = (bytes: number | null | undefined) => {
  if (!hasNumber(bytes)) return MISSING
  return bytes < 1024 * 1024 ? `${Math.round(bytes / 1024)} KB` : `${number(bytes / 1024 / 1024, 1)} MB`
}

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
    length: (value: number | null | undefined, units?: Units) => {
      if (!hasNumber(value)) return MISSING
      if (!units?.to_meters) return `${number(value)} ${unknown}`
      const metres = value * units.to_meters
      return metres > 0 && metres < SMALL.length ? `${short(metres * 1000)} mm` : `${number(metres)} m`
    },

    area: (value: number | null | undefined, units?: Units) => {
      if (!hasNumber(value)) return MISSING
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

/** Formats a dimension discrepancy, treating null/undefined/non-finite parsed overrides as hand-edited. */
export function dimensionDifference(
  issue: Pick<DimIssue, 'parsed_shown' | 'measured_cad'>,
  unit: string,
  check: Messages['check'],
): string {
  if (!hasNumber(issue.parsed_shown) || !hasNumber(issue.measured_cad)) return check.byHand
  const gap = difference(issue.parsed_shown, issue.measured_cad)
  if (gap === 0) return check.same
  const by = size(Math.abs(gap), unit)
  return gap > 0 ? check.tooLong(by) : check.tooShort(by)
}

/** About how many US dollars. Less than a cent is not nothing. */
export const dollars = (value: number) => (value < 0.01 ? '< $0.01' : `≈ $${value.toFixed(2)}`)
