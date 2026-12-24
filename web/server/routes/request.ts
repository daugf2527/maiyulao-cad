import type { Context } from 'hono'
import { CliError } from '../cli/run.ts'
import { getDoc } from '../documents/store.ts'

/** AutoCAD's own limit for the name of a layout or a block. */
const MAX_NAME = 255

/** The name of something in the drawing. */
export function nameOf(value: unknown): string {
  if (typeof value === 'string' && value.trim() !== '' && value.length <= MAX_NAME && !/\p{Cc}/u.test(value)) return value
  throw new CliError('BAD_NAME', 'That name is not valid.')
}

export const docOf = (c: Context) => getDoc(c.req.param('id') ?? '')
/** Without a layout, the CLI chooses one. */
export const layoutOf = (c: Context) => nameOf(c.req.query('layout') ?? 'auto')

/** Every answer must use the same coordinates, so the CLI's automatic rotation is always off. */
export const sheetArgs = (c: Context) => [`--layout=${layoutOf(c)}`, '--no-rotate']
