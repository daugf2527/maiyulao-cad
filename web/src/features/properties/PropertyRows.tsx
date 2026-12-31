import { LINE_WEIGHTS, type Settings } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import type { Theme } from '../../lib/types'
import { ChoiceMenu } from '../../ui/ChoiceMenu'
import { ColorMenu } from './ColorMenu'
import { BY_BLOCK, BY_LAYER, DEFAULT_WEIGHT, shared, type Look } from './look'
import { Row, ROW_BUTTON, RowValue } from './Row'
import { useColorName } from './useColorName'

type Props = {
  /** One for each selected object. */
  looks: Look[]
  /** The values are still being read. */
  loading: boolean
  layers: string[]
  lineTypes: string[]
  theme: Theme
  /** The colour of a layer, or of an object, on the page. */
  paint: (layer: string) => string
  paintLook: (look: Look) => string
  /** True where a value can also follow the layer again. The CLI cannot do that yet for objects that are already there. */
  byLayer?: boolean
  onSet: (settings: Settings) => void
}

const millimetres = (weight: number) => `${(weight / 100).toFixed(2)} mm`

/** The layer, colour, line type and line weight of the selected objects. Each one is a menu, as in AutoCAD's Quick Properties. */
export function PropertyRows({ looks, loading, layers, lineTypes, theme, paint, paintLook, byLayer = false, onSet }: Props) {
  const { t } = useI18n()
  const words = t.properties
  const colorName = useColorName()
  const [layer, color, lineType, weight] = [shared(looks, 'layer'), shared(looks, 'color'), shared(looks, 'lineType'), shared(looks, 'weight')]

  /** `undefined` means that the objects differ, and `null` that nobody knows. */
  const show = <T,>(value: T | null | undefined, name: (value: T) => string) =>
    value === undefined ? words.varies : value === null ? (loading ? '…' : words.unknown) : name(value)
  const lineTypeName = (name: string) =>
    name.toLowerCase() === BY_LAYER.lineType.toLowerCase() ? words.byLayer : name.toLowerCase() === BY_BLOCK.lineType.toLowerCase() ? words.byBlock : name
  const names: Record<number, string> = { [BY_LAYER.weight]: words.byLayer, [BY_BLOCK.weight]: words.byBlock, [DEFAULT_WEIGHT]: words.default }
  const weightName = (value: number) => names[value] ?? millimetres(value)

  return (
    <div className="flex flex-col">
      <Row name={t.selection.layer}>
        <ChoiceMenu
          label={t.selection.layer}
          button={<RowValue text={show(layer, String)} dot={layer ? paint(layer) : undefined} />}
          buttonClass={ROW_BUTTON}
          choices={layers.map((name) => ({ id: name, name, color: paint(name) }))}
          value={layer ?? undefined}
          onChange={(name) => onSet({ layer: name })}
        />
      </Row>
      <Row name={words.color}>
        <ColorMenu
          label={words.color}
          button={
            <RowValue
              text={show(color, (value) => (typeof value === 'string' ? value : value === BY_LAYER.color ? words.byLayer : value === BY_BLOCK.color ? words.byBlock : colorName(value)))}
              dot={color === undefined || color === null || (color === BY_LAYER.color && layer === undefined) ? undefined : paintLook(looks[0]!)}
            />
          }
          buttonClass={ROW_BUTTON}
          value={color}
          theme={theme}
          onByLayer={byLayer ? () => onSet({ color: BY_LAYER.color }) : undefined}
          onChange={(index) => onSet({ color: index })}
        />
      </Row>
      <Row name={words.lineType}>
        <ChoiceMenu
          label={words.lineType}
          button={<RowValue text={show(lineType, lineTypeName)} />}
          buttonClass={ROW_BUTTON}
          choices={lineTypes.map((name) => ({ id: name, name: lineTypeName(name) }))}
          value={lineTypes.find((name) => name.toLowerCase() === lineType?.toLowerCase())}
          onChange={(name) => onSet({ linetype: name })}
        />
      </Row>
      <Row name={words.weight}>
        <ChoiceMenu
          label={words.weight}
          button={<RowValue text={show(weight, weightName)} />}
          buttonClass={ROW_BUTTON}
          choices={[...(byLayer ? [BY_LAYER.weight] : []), ...LINE_WEIGHTS].map((value) => ({ id: `${value}`, name: weightName(value) }))}
          value={`${weight}`}
          onChange={(value) => onSet({ lineweight: Number(value) })}
        />
      </Row>
    </div>
  )
}
