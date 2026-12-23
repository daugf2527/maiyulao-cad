import { CheckIcon, LanguagesIcon } from 'lucide-react'
import { Menu } from './Menu'

/** Only English is written so far. Set `ready` when a translation is added. */
const LANGUAGES = [
  { code: 'en', name: 'English', ready: true },
  { code: 'zh-CN', name: '简体中文', ready: false },
]
const CURRENT = 'en'

export const LanguageMenu = () => (
  <Menu label="Language" button={<LanguagesIcon className="size-3.5" />} menuClass="w-40 py-1">
    {(close) =>
      LANGUAGES.map(({ code, name, ready }) => (
        <button
          key={code}
          type="button"
          role="menuitemradio"
          aria-checked={code === CURRENT}
          disabled={!ready}
          className="row px-2 disabled:opacity-60"
          onClick={close}
        >
          <span lang={code} className="flex-1 font-medium text-ink">{name}</span>
          {code === CURRENT && <CheckIcon className="size-3.5 text-accent-ink" aria-hidden="true" />}
          {!ready && <span className="text-xs text-muted">Soon</span>}
        </button>
      ))
    }
  </Menu>
)
