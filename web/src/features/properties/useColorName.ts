import { useI18n } from '../../i18n/useI18n'

type Named = keyof ReturnType<typeof useI18n>['t']['properties']['colors']

/** AutoCAD's name or number for a colour. */
export function useColorName() {
  const { properties } = useI18n().t
  return (index: number) => properties.colors[index as Named] ?? properties.colorNumber(index)
}
