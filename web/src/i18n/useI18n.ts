import { createContext, use } from 'react'
import type { Format } from '../lib/format.ts'
import type { Messages } from './en.ts'
import type { Language } from './languages.ts'

export type I18n = {
  language: Language
  setLanguage: (language: Language) => void
  /** Every word on the page: `t.layers.title`. */
  t: Messages
  /** Values with words in them, such as lengths and object names. */
  fmt: Format
}

export const I18nContext = createContext<I18n | null>(null)

export function useI18n(): I18n {
  const value = use(I18nContext)
  if (!value) throw new Error('useI18n needs I18nProvider around it.')
  return value
}
