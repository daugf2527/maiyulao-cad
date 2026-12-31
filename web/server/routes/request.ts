import type { Context } from 'hono'
import { text } from 'node:stream/consumers'
import { CliError, parseJson, type Json } from '../cli/run.ts'
import { limited } from '../documents/files.ts'
import { getDoc } from '../documents/store.ts'
import { isName } from '../names.ts'

/** A thousand notes of the longest kind take about 3 MB. Nothing else that the page sends comes near that. */
const MAX_BODY = 8 * 1024 * 1024

/** The name of something in the drawing. */
export function nameOf(value: unknown): string {
  if (isName(value)) return value
  throw new CliError('BAD_NAME', 'That name is not valid.')
}

export const badRequest = () => new CliError('BAD_REQUEST', 'The helper could not read this request.')
export const tooBig = () => new CliError('REQUEST_TOO_BIG', 'That is too much for one request.')

/** The body of a request, which is always one JSON object. */
export async function bodyOf(c: Context, max = MAX_BODY): Promise<Json> {
  const body = parseJson(await text(limited(c.req.raw.body, max, tooBig)))
  if (!body) throw badRequest()
  return body
}

export const docOf = (c: Context) => getDoc(c.req.param('id') ?? '')
/** Without a layout, the CLI chooses one. */
export const layoutOf = (c: Context) => nameOf(c.req.query('layout') ?? 'auto')

/** Every answer must use the same coordinates, so the CLI's automatic rotation is always off. */
export const sheetArgs = (c: Context) => [`--layout=${layoutOf(c)}`, '--no-rotate']
