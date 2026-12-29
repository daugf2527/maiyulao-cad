import { memo } from 'react'
import { gridLimit, gridStep, gridTicks, MAJOR } from '../points/gridStep'
import { fromScreen, sheetToWorld, toScreen, worldPerPixel, worldToSheet, type Sheet, type Size, type View } from './view'

/** Lines on round numbers behind the drawing. Their distance follows the zoom. */
export const Grid = memo(function Grid({ sheet, view, screen }: { sheet: Sheet; view: View; screen: Size }) {
  const step = gridStep(worldPerPixel(sheet, view))
  const world = (x: number, y: number) => sheetToWorld(sheet, fromScreen(view, { x, y }))
  const [low, high] = [world(0, screen.height), world(screen.width, 0)]
  /** Half pixels keep a line of one pixel sharp. */
  const crisp = (value: number) => Math.round(value) + 0.5
  const paths = { minor: '', major: '' }
  const add = (index: number, line: string) => {
    paths[index % MAJOR === 0 ? 'major' : 'minor'] += line
  }
  for (const i of gridTicks(low.x, high.x, step, gridLimit(screen.width))) {
    add(i, `M${crisp(toScreen(view, worldToSheet(sheet, { x: i * step, y: 0 })).x)} 0V${screen.height}`)
  }
  for (const i of gridTicks(low.y, high.y, step, gridLimit(screen.height))) {
    add(i, `M0 ${crisp(toScreen(view, worldToSheet(sheet, { x: 0, y: i * step })).y)}H${screen.width}`)
  }
  return (
    <svg className="pointer-events-none absolute inset-0 size-full" stroke="var(--ink)" aria-hidden="true" data-grid={step}>
      <path d={paths.minor} strokeOpacity={0.055} />
      <path d={paths.major} strokeOpacity={0.12} />
    </svg>
  )
})
