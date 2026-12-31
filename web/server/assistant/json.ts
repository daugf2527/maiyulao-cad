import type { Json } from '../cli/run.ts'

/** What a program prints can have any shape. These give something to read from in any case. */
export const object = (value: unknown): Json => (value && typeof value === 'object' ? (value as Json) : {})
export const list = (value: unknown): Json[] => (Array.isArray(value) ? value.map(object) : [])
