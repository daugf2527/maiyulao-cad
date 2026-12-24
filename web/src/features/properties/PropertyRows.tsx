import type { ReactNode } from 'react'
import { ChevronDownIcon } from 'lucide-react'
import { LINE_WEIGHTS, type Settings } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import type { Theme } from '../../lib/types'
import { ChoiceMenu } from '../../ui/ChoiceMenu'
import { ColorMenu } from './ColorMenu'
import { BY_BLOCK, BY_LAYER, DEFAULT_WEIGHT, shared, type Look } from './look'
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
  onSet: (settings: Settings) => void
}

const BUTTON = 'control -mr-1.5 max-w-36 justify-end! px-1.5 text-xs text-ink!'
const millimetres = (weight: number) => `${(weight / 100).toFixed(2)} mm`

const Dot = ({ color }: { color: string }) => <span className="size-2 shrink-0 rounded-[3px]" style={{ background: color }} />

function Row({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-3 text-xs">
      <span className="shrink-0 text-muted">{name}</span>
      {children}
    </div>
  )
}

/** The layer, colour, line type and line weight of the selected objects. Each one is a menu, as in AutoCAD's Quick Properties. */
export function PropertyRows({ looks, loading, layers, lineTypes, theme, paint, paintLook, onSet }: Props) {
  const { t } = useI18n()
  const words = t.properties
  const colorName = useColorName()
  const [layer, color, lineType, weight] = [shared(looks, 'layer'), shared(looks, 'color'), shared(looks, 'lineType'), shared(looks, 'weight')]

  /** `undefined` means that the objects differ, and `null` that nobody knows. */
  const show = <T,>(value: T | null | undefined, name: (value: T) => string) =>
    value === undefined ? words.varies : value === null ? (loading ? '…' : words.unknown) : name(value)
  const face = (text: string, dot?: string) => (
    <>
      {dot && <Dot color={dot} />}
      <span className="min-w-0 truncate">{text}</span>
      <ChevronDownIcon className="size-3 shrink-0 text-muted" aria-hidden="true" />
    </>
  )
  const lineTypeName = (name: string) =>
    name.toLowerCase() === BY_LAYER.lineType.toLowerCase() ? words.byLayer : name.toLowerCase() === BY_BLOCK.lineType.toLowerCase() ? words.byBlock : name
  const names: Record<number, string> = { [BY_LAYER.weight]: words.byLayer, [BY_BLOCK.weight]: words.byBlock, [DEFAULT_WEIGHT]: words.default }

  return (
    <div className="flex flex-col">
      <Row name={t.selection.layer}>
        <ChoiceMenu
          label={t.selection.layer}
          button={face(show(layer, String), layer ? paint(layer) : undefined)}
          buttonClass={BUTTON}
          choices={layers.map((name) => ({ id: name, name, color: paint(name) }))}
          value={layer ?? undefined}
          onChange={(name) => onSet({ layer: name })}
        />
      </Row>
      <Row name={words.color}>
        <ColorMenu
          label={words.color}
          button={face(
            show(color, (value) => (typeof value === 'string' ? value : value === BY_LAYER.color ? words.byLayer : value === BY_BLOCK.color ? words.byBlock : colorName(value))),
            color === undefined || color === null || (color === BY_LAYER.color && layer === undefined) ? undefined : paintLook(looks[0]!),
          )}
          buttonClass={BUTTON}
          value={color}
          theme={theme}
          onChange={(index) => onSet({ color: index })}
        />
      </Row>
      <Row name={words.lineType}>
        <ChoiceMenu
          label={words.lineType}
          button={face(show(lineType, lineTypeName))}
          buttonClass={BUTTON}
          choices={lineTypes.map((name) => ({ id: name, name: lineTypeName(name) }))}
          value={lineTypes.find((name) => name.toLowerCase() === lineType?.toLowerCase())}
          onChange={(name) => onSet({ linetype: name })}
        />
      </Row>
      <Row name={words.weight}>
        <ChoiceMenu
          label={words.weight}
          button={face(show(weight, (value) => names[value] ?? millimetres(value)))}
          buttonClass={BUTTON}
          choices={LINE_WEIGHTS.map((value) => ({ id: `${value}`, name: millimetres(value) }))}
          value={`${weight}`}
          onChange={(value) => onSet({ lineweight: Number(value) })}
        />
      </Row>
    </div>
  )
}
