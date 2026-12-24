import { en, type Messages } from './en.ts'
import { zhCN } from './zh-CN.ts'

/** To add a language: write its file next to `en.ts`, then add it here. */
export const LANGUAGES = {
  en: { name: 'English', messages: en },
  'zh-CN': { name: '简体中文', messages: zhCN },
} satisfies Record<string, { name: string; messages: Messages }>

export type Language = keyof typeof LANGUAGES

const isLanguage = (value: string | null): value is Language => value !== null && Object.hasOwn(LANGUAGES, value)

/** The saved choice, or else the first browser language we have. Any kind of Chinese gets Simplified Chinese. */
export function pickLanguage(saved: string | null, browser: readonly string[]): Language {
  if (isLanguage(saved)) return saved
  for (const tag of browser) {
    const base = tag.toLowerCase().split('-')[0]
    if (base === 'zh') return 'zh-CN'
    if (base === 'en') return 'en'
  }
  return 'en'
}
