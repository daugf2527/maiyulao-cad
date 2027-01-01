/**
 * Names of layers and styles are the same in any case, as AutoCAD compares them (`normalize_name` in acadrust, which the CLI
 * looks them up with): each letter becomes one upper-case letter, and a letter outside ASCII never becomes an ASCII one. So
 * `ölçü` is `ÖLÇÜ`, but the Turkish `ı` stays apart from `I`, and `ß` is not `SS`.
 */
function upper(letter: string): string {
  const up = letter.toUpperCase()
  return [...up].length === 1 && (letter.codePointAt(0)! < 0x80 || up.codePointAt(0)! >= 0x80) ? up : letter
}

/** The name as the CLI finds it in a table. */
export const tableKey = (name: string): string => Array.from(name, upper).join('')

/** The one of the table with this name, in whatever case it is written. */
export function byName<T extends { name: string }>(table: readonly T[], name: unknown): T | undefined {
  if (typeof name !== 'string') return undefined
  const key = tableKey(name)
  return table.find((one) => tableKey(one.name) === key)
}
