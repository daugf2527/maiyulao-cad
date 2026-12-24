import { LanguagesIcon } from 'lucide-react'
import { LANGUAGES, type Language } from '../i18n/languages'
import { useI18n } from '../i18n/useI18n'
import { ChoiceMenu } from './ChoiceMenu'

const CHOICES = (Object.keys(LANGUAGES) as Language[]).map((id) => ({ id, name: LANGUAGES[id].name, lang: id }))

export function LanguageMenu() {
  const { t, language, setLanguage } = useI18n()
  return (
    <ChoiceMenu
      label={t.common.language}
      button={<LanguagesIcon className="size-3.5" />}
      choices={CHOICES}
      value={language}
      onChange={setLanguage}
    />
  )
}
