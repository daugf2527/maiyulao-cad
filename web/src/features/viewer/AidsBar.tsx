import { createLucideIcon, MagnetIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { keysFor, osFrom } from '../../lib/platform'
import { IconButton } from '../../ui/Buttons'

/** Two lines at a right angle. The icon set has none for this. */
const OrthoIcon = createLucideIcon('ortho', [
  ['path', { d: 'M4 3v17h17', key: 'lines' }],
  ['path', { d: 'M4 13h7v7', key: 'corner' }],
])
const KEYS = keysFor(osFrom(navigator.userAgent))

/** The drawing aids, as in AutoCAD's status bar. It only has the ones that work. */
export function AidsBar({ snap, ortho, onSnap, onOrtho }: { snap: boolean; ortho: boolean; onSnap: () => void; onOrtho: () => void }) {
  const { t } = useI18n()
  return (
    <div
      role="toolbar"
      aria-label={t.aids.label}
      className="floating flex items-center gap-0.5 rounded-[10px] p-1"
      onMouseDown={(event) => event.preventDefault()}
    >
      <IconButton label={t.tools.withKeys(t.aids.snap(snap), KEYS.snap.join(' '))} aria-pressed={snap} onClick={onSnap}>
        <MagnetIcon className="size-3.5" />
      </IconButton>
      <IconButton label={t.tools.withKeys(t.aids.ortho(ortho), KEYS.ortho.join(' '))} aria-pressed={ortho} onClick={onOrtho}>
        <OrthoIcon className="size-3.5" />
      </IconButton>
    </div>
  )
}
