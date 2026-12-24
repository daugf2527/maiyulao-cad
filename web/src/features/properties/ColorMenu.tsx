import type { ReactNode } from 'react'
import { paletteColor } from '../../lib/colors'
import type { Theme } from '../../lib/types'
import { Menu } from '../../ui/Menu'
import { tip } from '../../ui/tip'
import { useColorName } from './useColorName'

const range = (from: number, to: number, step = 1) => Array.from({ length: Math.floor((to - from) / step) + 1 }, (_, i) => from + i * step)
/** As in AutoCAD: the colours with a name, the greys, and then the whole colour wheel with one hue in each row. */
const SIMPLE = [range(1, 9), range(250, 255)]
const HUES = range(10, 240, 10).map((first) => range(first, first + 9))

/** Picks one of AutoCAD's 255 colours. */
export function ColorMenu({ label, button, buttonClass, value, theme, onChange }: {
  label: string
  button: ReactNode
  buttonClass: string
  value: number | string | null | undefined
  theme: Theme
  onChange: (index: number) => void
}) {
  const nameOf = useColorName()
  const swatch = (index: number, look: string) => (
    <button
      key={index}
      type="button"
      role="menuitemradio"
      aria-checked={index === value}
      aria-label={nameOf(index)}
      {...tip(nameOf(index))}
      className={`${look} relative ring-ink ring-offset-1 ring-offset-raised hover:z-10 hover:ring-1 aria-checked:z-10 aria-checked:ring-2`}
      style={{ background: paletteColor(index, theme) }}
      onClick={() => onChange(index)}
    />
  )
  return (
    // As wide as the card, so it is never cut off.
    <Menu label={label} button={button} buttonClass={buttonClass} menuClass="w-58 p-2!">
      <div className="flex justify-between">
        {SIMPLE.map((group) => <div key={group[0]} className="flex gap-px">{group.map((index) => swatch(index, 'size-3.5 rounded-[3px]'))}</div>)}
      </div>
      <div className="mt-2 grid grid-flow-col grid-cols-24 grid-rows-10">
        {HUES.flat().map((index) => swatch(index, 'h-3 rounded-[1px]'))}
      </div>
    </Menu>
  )
}
