import { ChevronDownIcon, createLucideIcon, Grid3x3Icon, GripIcon, MagnetIcon, type LucideIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { shortName } from '../../lib/commands'
import { KEYS } from '../../lib/keys'
import type { Aid } from '../../lib/types'
import { IconButton } from '../../ui/Buttons'
import { ChoiceMenu } from '../../ui/ChoiceMenu'
import { POLAR_STEPS, type Aids } from './useAids'

/** The icon set has none for these. */
const OrthoIcon = createLucideIcon('ortho', [
  ['path', { d: 'M4 3v17h17', key: 'lines' }],
  ['path', { d: 'M4 13h7v7', key: 'corner' }],
])
const PolarIcon = createLucideIcon('polar', [
  ['path', { d: 'M21 20H4L16 5', key: 'lines' }],
  ['path', { d: 'M13 20a9 9 0 0 0-3.4-7', key: 'arc' }],
])
const TrackIcon = createLucideIcon('track', [
  ['path', { d: 'M4 8h8M8 4v8', key: 'plus' }],
  ['path', { d: 'M8 16v1M8 20v1M16 8h1M20 8h1', key: 'dots' }],
  ['path', { d: 'M17 14v6M14 17h6', key: 'end' }],
])
const WeightIcon = createLucideIcon('line-weight', [
  ['path', { d: 'M4 6h16', strokeWidth: 1, key: 'thin' }],
  ['path', { d: 'M4 11.5h16', strokeWidth: 2.5, key: 'middle' }],
  ['path', { d: 'M4 18h16', strokeWidth: 4.5, key: 'thick' }],
])
/** In the order of AutoCAD's status bar. AutoCAD has no key for the last one. */
const BUTTONS: { id: Aid; Icon: LucideIcon }[] = [
  { id: 'grid', Icon: Grid3x3Icon },
  { id: 'gridSnap', Icon: GripIcon },
  { id: 'ortho', Icon: OrthoIcon },
  { id: 'polar', Icon: PolarIcon },
  { id: 'track', Icon: TrackIcon },
  { id: 'snap', Icon: MagnetIcon },
  { id: 'lineWeights', Icon: WeightIcon },
]

/** The drawing aids, as in AutoCAD's status bar. It only has the ones that work. */
export function AidsBar({ aids }: { aids: Aids }) {
  const { t } = useI18n()
  return (
    <div
      role="toolbar"
      aria-label={t.aids.label}
      className="floating flex items-center gap-0.5 rounded-[10px] p-1"
      onMouseDown={(event) => event.preventDefault()}
    >
      {BUTTONS.map(({ id, Icon }) => {
        const on = aids.on.has(id)
        return (
          <div key={id} className="flex">
            <IconButton
              label={t.aids.state(t.aids[id], on)}
              {...(id === 'lineWeights' ? { typed: shortName(id) } : { keys: KEYS[id] })}
              aria-pressed={on}
              onClick={() => aids.toggle(id)}
            >
              <Icon className="size-3.5" />
            </IconButton>
            {id === 'polar' && (
              <ChoiceMenu
                up
                label={t.aids.polarStep}
                button={<ChevronDownIcon className="size-3" />}
                buttonClass="control min-w-0! -ml-1 px-0.5"
                choices={POLAR_STEPS.map((step) => ({ id: `${step}`, name: `${step}°` }))}
                value={`${aids.polarStep}`}
                onChange={(step) => aids.setPolarStep(Number(step))}
              />
            )}
          </div>
        )
      })}
    </div>
  )
}
