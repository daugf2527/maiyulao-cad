import { en, type Messages } from './en.ts'
import { fr } from './fr.ts'
import { ja } from './ja.ts'
import { ko } from './ko.ts'
import { ru } from './ru.ts'
import { zhCN } from './zh-CN.ts'

/** To add a language: write its file next to `en.ts`, then add it here. */
export const LANGUAGES = {
  en: { name: 'English', messages: en },
  'zh-CN': { name: '简体中文', messages: zhCN },
  ja: { name: '日本語', messages: ja },
  ko: { name: '한국어', messages: ko },
  ru: { name: 'Русский', messages: ru },
  fr: { name: 'Français', messages: fr },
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
    if (base === 'ja' || base === 'ko' || base === 'ru' || base === 'fr') return base
  }
  return 'en'
}
