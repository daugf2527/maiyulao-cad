import type { Change, Units } from './types'

const SHORT: Record<string, string> = {
  millimeters: 'mm', centimeters: 'cm', meters: 'm', kilometers: 'km', inches: 'in', feet: 'ft',
}

const number = (value: number, digits = 2) =>
  value.toLocaleString('en', { minimumFractionDigits: digits, maximumFractionDigits: digits })

export const count = (value: number) => value.toLocaleString('en')
export const plural = (value: number, one: string, many = `${one}s`) => `${count(value)} ${value === 1 ? one : many}`
export const unitName = (name?: string) => SHORT[name?.toLowerCase() ?? ''] ?? 'units'

/** Drawings without a known unit are shown in plain "units". We never guess metres. */
export function length(value: number, units?: Units): string {
  return units?.to_meters ? `${number(value * units.to_meters)} m` : `${number(value)} units`
}

export function area(value: number, units?: Units): string {
  return units?.to_meters ? `${number(value * units.to_meters ** 2)} m²` : `${number(value)} units²`
}

/** A size exactly as the drawing measures it, without rounding noise. */
export const size = (value: number, unit: string) => `${Number(value.toFixed(3))} ${unit}`

export const fileSize = (bytes: number) =>
  bytes < 1024 * 1024 ? `${Math.round(bytes / 1024)} KB` : `${number(bytes / 1024 / 1024, 1)} MB`

export const oneLine = (text: string) => text.replace(/\s+/g, ' ').trim()

const ENTITY: Record<string, string> = {
  LINE: 'Line', LWPOLYLINE: 'Polyline', POLYLINE: 'Polyline', ARC: 'Arc', CIRCLE: 'Circle', ELLIPSE: 'Ellipse',
  SPLINE: 'Curve', TEXT: 'Text', MTEXT: 'Text', ATTRIB: 'Block text', INSERT: 'Block', HATCH: 'Fill',
  DIMENSION: 'Dimension', POINT: 'Point', ACAD_TABLE: 'Table', LEADER: 'Leader', MULTILEADER: 'Leader',
  SOLID: 'Solid', VIEWPORT: 'Viewport', IMAGE: 'Image', WIPEOUT: 'Mask',
}
export const entityName = (type: string) =>
  ENTITY[type] ?? type.charAt(0) + type.slice(1).toLowerCase().replaceAll('_', ' ')

export const changeKey = (change: Change) => `${change.status}-${change.handle}-${change.bbox?.join() ?? ''}`

/** Turns the CLI's "text: '8000' -> '8500'" into "Text: 8000 → 8500". */
export const changeDetail = (detail: string) => {
  const plain = detail.replace(/'([^']*)' -> '([^']*)'/g, '$1 → $2').replaceAll(' -> ', ' → ')
  return plain.charAt(0).toUpperCase() + plain.slice(1)
}
