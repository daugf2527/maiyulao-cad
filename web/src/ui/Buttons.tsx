import type { ComponentProps } from 'react'
import { MoonIcon, SunIcon } from 'lucide-react'
import { useI18n } from '../i18n/useI18n'
import type { Theme } from '../lib/types'

export function IconButton({ label, className = '', ...props }: ComponentProps<'button'> & { label: string }) {
  return <button type="button" aria-label={label} title={label} className={`control ${className}`} {...props} />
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
