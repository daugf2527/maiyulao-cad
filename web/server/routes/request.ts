import type { Context } from 'hono'
import { getDoc } from '../documents/store.ts'

export const docOf = (c: Context) => getDoc(c.req.param('id') ?? '')
export const layoutOf = (c: Context) => c.req.query('layout') ?? 'auto'

/** Every answer must use the same coordinates, so the CLI's automatic rotation is always off. */
export const sheetArgs = (c: Context) => [`--layout=${layoutOf(c)}`, '--no-rotate']
