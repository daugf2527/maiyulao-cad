/** AutoCAD's own limit for the name of a layer, a layout or a block. */
export const MAX_NAME = 255

/**
 * A name that something in a drawing can have. Control characters are never part of one, and the CLI cannot be started with
 * some of them, nor with half of an emoji (a lone surrogate), as `isLine` says for texts.
 */
export const isName = (value: unknown): value is string =>
  typeof value === 'string' && value.trim() !== '' && value.length <= MAX_NAME && !/[\p{Cc}\p{Cs}]/u.test(value)
