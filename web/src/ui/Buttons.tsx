import type { ComponentProps } from 'react'
import { MoonIcon, SunIcon } from 'lucide-react'
import { useI18n } from '../i18n/useI18n'
import type { Theme } from '../lib/types'
import type { KeysProps } from './Keys'
import { tip } from './tip'

/** `typed` and `keys` show how to do the same from the keyboard. */
export function IconButton({ label, typed, keys, className = '', ...props }: ComponentProps<'button'> & KeysProps & { label: string }) {
  const { t } = useI18n()
  const shortcut = typed ?? keys?.join(' ')
  return (
    <button
      type="button"
      aria-label={shortcut ? t.tools.withKeys(label, shortcut) : label}
      {...tip(label, { typed, keys })}
      className={`control ${className}`}
      {...props}
    />
  )
}

export function ThemeButton({ theme, onClick }: { theme: Theme; onClick: () => void }) {
  const { t } = useI18n()
  const Icon = theme === 'dark' ? SunIcon : MoonIcon
  return (
    <IconButton label={theme === 'dark' ? t.common.lightMode : t.common.darkMode} onClick={onClick}>
      <Icon className="size-3.5" />
    </IconButton>
  )
}

/** The button at the bottom of a panel that saves a file. */
export function SaveButton({ saving, children, onClick }: { saving: boolean; children: string; onClick: () => void }) {
  const { t } = useI18n()
  return (
    <button type="button" className="control outlined m-3 mt-2" disabled={saving} onClick={onClick}>
      {saving ? t.common.saving : children}
    </button>
  )
}
