import type { ComponentProps } from 'react'
import type { DimStyle } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import { ChoiceMenu } from '../../ui/ChoiceMenu'
import { FloatingCard } from '../../ui/FloatingCard'
import { PropertyRows } from './PropertyRows'
import { Row, ROW_BUTTON, RowValue } from './Row'
import type { NewLook } from './useNewLook'

type Props = Omit<ComponentProps<typeof PropertyRows>, 'looks' | 'loading' | 'byLayer'> & { look: NewLook; dimStyles: DimStyle[]; onClose: () => void }

/** What the next new objects look like. */
export function NewLookCard({ look, dimStyles, onClose, ...rows }: Props) {
  const { t } = useI18n()
  const words = t.properties
  const nameOf = ({ name, height }: DimStyle) => words.dimStyleHeight(name, `${Number(height.toPrecision(3))}`)
  // The style in use is always there, also before the drawing was read.
  const styles = dimStyles.length > 0 ? dimStyles : [look.dimStyle]
  return (
    <FloatingCard title={words.forNew} onClose={onClose}>
      <PropertyRows {...rows} looks={[look.look]} loading={false} byLayer />
      <Row name={words.dimStyle}>
        <ChoiceMenu
          label={words.dimStyle}
          button={<RowValue text={look.dimStyle.name} />}
          buttonClass={ROW_BUTTON}
          choices={styles.map((style) => ({ id: style.name, name: nameOf(style) }))}
          value={look.dimStyle.name}
          onChange={look.setDimStyle}
        />
      </Row>
    </FloatingCard>
  )
}
