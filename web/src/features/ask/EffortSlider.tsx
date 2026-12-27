import type { CSSProperties } from 'react'
import { useI18n } from '../../i18n/useI18n'
import { lookUp } from '../../lib/format'

type Props = {
  id: string
  /** From little to much. */
  efforts: string[]
  /** None when the AI program decides. */
  effort?: string
  onChange: (effort: string | undefined) => void
  /** Where it opens, see `.prompt-menu`. */
  place: CSSProperties
}

/** How hard the AI thinks. The highest level is in the accent colour, and also lights up the bar. */
export function EffortSlider({ id, efforts, effort, onChange, place }: Props) {
  const { ask } = useI18n().t
  const nameOf = (level: string) => lookUp(ask.efforts, level) ?? level
  const last = efforts.length - 1
  const at = effort ? efforts.indexOf(effort) : Math.floor(last / 2)
  const name = effort ? nameOf(effort) : ask.defaultEffort
  const pick = (value: string) => onChange(efforts[Number(value)])
  return (
    <div id={id} role="dialog" aria-label={ask.effort} className="prompt-menu floating pop flex flex-col gap-2 rounded-lg p-2.5" style={place}>
      <p key={name} className={`pop text-center font-semibold ${effort && at === last ? 'text-accent-ink' : 'text-ink'}`}>{name}</p>
      <div
        className="effort"
        data-auto={effort ? undefined : ''}
        data-max={effort && at === last ? '' : undefined}
        style={{ '--at': last > 0 ? at / last : 1 } as CSSProperties}
      >
        <span className="effort-fill">
          {/* A new one for every level, so each change gives one glint. */}
          {effort && <span key={effort} className="effort-glare" />}
        </span>
        <span className="effort-ticks">{efforts.map((level) => <i key={level} />)}</span>
        <span className="effort-thumb" />
        <input
          type="range"
          min={0}
          max={last}
          step={1}
          value={at}
          aria-label={ask.effort}
          aria-valuetext={name}
          onChange={(event) => pick(event.target.value)}
          // The level under the pointer may be the one where the slider already waits.
          onPointerUp={(event) => pick(event.currentTarget.value)}
        />
      </div>
      <button type="button" className="control px-2 text-xs" aria-pressed={!effort} onClick={() => onChange(undefined)}>{ask.autoEffort}</button>
    </div>
  )
}
