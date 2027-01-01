import { MAX_CELLS, MAX_LONG_TEXT, MAX_TEXT, type Vec } from '../../shared/types.ts'

/** What a request claims to be, before it is checked. */
export type Raw = Record<string, unknown>

export const isRaw = (value: unknown): value is Raw => typeof value === 'object' && value !== null && !Array.isArray(value)
export const isNumber = (value: unknown): value is number => Number.isFinite(value)
export const isSize = (value: unknown): value is number => isNumber(value) && value > 0
export const isVec = (value: unknown): value is Vec => Array.isArray(value) && value.length === 2 && value.every(isNumber)
export const isPair = (value: unknown): value is [Vec, Vec] => Array.isArray(value) && value.length === 2 && value.every(isVec)
export const isHandle = (value: unknown): value is string => typeof value === 'string' && /^[0-9A-F]{1,16}$/i.test(value)
export const isCount = (value: unknown): value is number => Number.isInteger(value) && Number(value) >= 1 && Number(value) <= MAX_CELLS
/** One line of text, which may be empty. The CLI takes no tabs, no new lines (`check_text` in properties.rs) and no half of an emoji. */
export const isLine = (value: unknown): value is string => typeof value === 'string' && value.length <= MAX_TEXT && !/[\p{Cc}\p{Cs}]/u.test(value)
/** A text with several lines (`encode_mtext_content` in entities.rs). */
export const isLongText = (value: unknown): value is string =>
  typeof value === 'string' && value.trim() !== '' && value.length <= MAX_LONG_TEXT && !/[^\P{Cc}\n]|\p{Cs}/u.test(value)
export const isOneOf = <T extends string>(value: unknown, choices: readonly T[]): value is T => choices.some((choice) => choice === value)
export const isList = <T>(value: unknown, fits: (item: unknown) => item is T): value is T[] => Array.isArray(value) && value.every(fits)
