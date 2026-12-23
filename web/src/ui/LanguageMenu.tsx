import { CheckIcon, LanguagesIcon } from 'lucide-react'
import { LANGUAGES, type Language } from '../i18n/languages'
import { useI18n } from '../i18n/useI18n'
import { Menu } from './Menu'

export function LanguageMenu() {
  const { t, language, setLanguage } = useI18n()
  return (
    <Menu label={t.common.language} button={<LanguagesIcon className="size-3.5" />} menuClass="w-40 py-1">
      {(close) =>
        (Object.keys(LANGUAGES) as Language[]).map((id) => (
          <button
            key={id}
            type="button"
            role="menuitemradio"
            aria-checked={id === language}
            className="row px-2"
            onClick={() => {
              setLanguage(id)
              close()
            }}
          >
            <span lang={id} className="flex-1 font-medium text-ink">{LANGUAGES[id].name}</span>
            {id === language && <CheckIcon className="size-3.5 text-accent-ink" aria-hidden="true" />}
          </button>
        ))
      }
    </Menu>
  )
}
