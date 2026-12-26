import type { Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import { distance } from '../../../lib/points'
import type { Units } from '../../../lib/types'
import { Ruler } from './Ruler'
import { Tag } from './Tag'

type Props = { from: Point; to: Point; units?: Units; place: (p: Point) => Point }

/** The line between two points with its length above it. */
export function Measurement({ from, to, units, place }: Props) {
  const { fmt } = useI18n()
  const [a, b] = [place(from), place(to)]
  return (
    <>
      <Ruler from={a} to={b} />
      <Tag x={(a.x + b.x) / 2} y={(a.y + b.y) / 2 - 28} look="accent" centred>{fmt.length(distance(from, to), units)}</Tag>
    </>
  )
}
