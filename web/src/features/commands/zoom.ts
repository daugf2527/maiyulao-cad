import type { Box } from '../../../shared/types.ts'
import { optionFor, type Option } from './options.ts'

/** What ZOOM can go to: a multiple of the size that fits everything, a part of the drawing, or the view before this one. */
export type ZoomTo = number | Box | 'all' | 'previous'

export const ZOOM_OPTIONS: Option[] = ['extents', 'previous']
/** `2` or `2X` in AutoCAD. */
const SCALE = /^(\d+\.?\d*|\.\d+)X?$/i

export function readZoom(text: string): ZoomTo | null {
  const option = optionFor(ZOOM_OPTIONS, text)
  if (option) return option === 'extents' ? 'all' : 'previous'
  const scale = Number(SCALE.exec(text)?.[1])
  return scale > 0 ? scale : null
}
