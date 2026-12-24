/** AutoCAD's own limit for the name of a layer, a layout or a block. */
export const MAX_NAME = 255

/** A name that something in a drawing can have. Control characters are never part of one, and the CLI cannot be started with some of them. */
export const isName = (value: unknown): value is string =>
  typeof value === 'string' && value.trim() !== '' && value.length <= MAX_NAME && !/\p{Cc}/u.test(value)
