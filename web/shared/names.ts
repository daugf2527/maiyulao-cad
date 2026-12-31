/**
 * Names in the tables of a drawing, such as its layers and styles, are the same in any case, as `Table::get` of acadrust
 * finds them (`normalize_name` in src/tables/mod.rs) and AutoCAD does: each letter is upper-cased when that gives one
 * letter, and a letter outside ASCII never becomes an ASCII one. So `ölçü` is `ÖLÇÜ`, but `ı` stays apart from `I` and
 * `ß` from `SS`, which `toUpperCase` alone would join.
 */
export const tableKey = (name: string) =>
  Array.from(name, (letter) => {
    const upper = letter.toUpperCase()
    return Array.from(upper).length === 1 && (letter.codePointAt(0)! < 0x80 || upper.codePointAt(0)! >= 0x80) ? upper : letter
  }).join('')

/** Whether two names in a table of a drawing are the same one. */
export const isSameName = (one: string, other: unknown) => typeof other === 'string' && tableKey(one) === tableKey(other)

/** The entry of a table with this name, in whatever case it is written. */
export const named = <T extends { name: string }>(entries: readonly T[], name: unknown): T | undefined => entries.find((entry) => isSameName(entry.name, name))
