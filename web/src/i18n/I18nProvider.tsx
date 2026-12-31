import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { formatFor } from '../lib/format'
import { LANGUAGES, pickLanguage, type Language } from './languages'
import { I18nContext } from './useI18n'

const SAVED_AS = 'maiyulao-language'

export function I18nProvider({ children }: { children: ReactNode }) {
  const [language, setLanguage] = useState(() => pickLanguage(localStorage.getItem(SAVED_AS), navigator.languages))

  useEffect(() => {
    // The browser uses this to pick the right Chinese letter shapes, and screen readers to pick a voice.
    document.documentElement.lang = language
    document.title = LANGUAGES[language].messages.page.title
  }, [language])

  const value = useMemo(() => {
    const t = LANGUAGES[language].messages
    return {
      language,
      setLanguage: (next: Language) => {
        localStorage.setItem(SAVED_AS, next)
        setLanguage(next)
      },
      t,
      fmt: formatFor(t),
    }
  }, [language])

  return <I18nContext value={value}>{children}</I18nContext>
}
