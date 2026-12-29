import type { BlockText, DimStyle, Own, Properties } from '../../shared/types.ts'

/** Files before AutoCAD 2007 use one of these for their text. Newer ones use UTF-8. */
const CODE_PAGES: Record<string, string> = { ANSI_932: 'shift_jis', ANSI_936: 'gbk', ANSI_949: 'euc-kr', ANSI_950: 'big5', ANSI_874: 'windows-874' }
const FIRST_UTF8 = 'AC1021'

/** What DXF writes when an object follows its layer. */
const BY_LAYER = { color: 256, weight: -1 }
/** What each number means in a DIMSTYLE record. The scale is 0 for a style that follows the sheet, which Model does not have. */
const DIM = { name: 2, scale: 40, height: 140, decimals: 271, point: 278, level: 73 }
const COMMA = 44
/** The most decimals that a size may have in AutoCAD. A damaged file can say anything. */
const MAX_DECIMALS = 8
/** The flag of a block text that is the same in every copy of the block, so nobody can change it. */
const CONSTANT = 2

function decoderFor(version: string, page: string): TextDecoder {
  const name = version >= FIRST_UTF8 ? 'utf-8' : (CODE_PAGES[page] ?? page.replace(/^ANSI_/, 'windows-'))
  try {
    return new TextDecoder(name)
  } catch {
    return new TextDecoder('windows-1252')
  }
}

const letters = (text: string) => text.replace(/\\U\+([0-9A-F]{4})/gi, (_, hex: string) => String.fromCharCode(parseInt(hex, 16)))

/** MTEXT without its codes for a new line and for `\`, `{` and `}`. Null when it also has a font, a colour or the like. */
export function plainText(raw: string): string | null {
  const plain = { '\\P': '\n', '\\~': '\u00a0', '\\\\': '\\', '\\{': '{', '\\}': '}', '^J': '\n', '^M': '', '^I': ' ', '^ ': '^' }
  let styled = false
  const text = letters(raw).replace(/\\.|[{}]|\^[JMI ]/gs, (code) => {
    if (!(code in plain)) styled = true
    return plain[code as keyof typeof plain] ?? ''
  })
  return styled ? null : text
}

/**
 * Picks the few properties that no command of the CLI tells out of the DXF copy that it writes. It gets one pair of
 * lines at a time, as DXF is a long list of a number and its value. `value` is Latin-1, so no byte is lost before the
 * code page is known.
 */
export function propertyReader() {
  const result: Properties = { showWeights: false, lineTypes: [], dimStyles: [], dimStyle: '', own: {} }
  let [version, page] = ['', '']
  let decoder: TextDecoder | undefined
  const decode = (value: string) => (decoder ??= decoderFor(version, page)).decode(Buffer.from(value, 'latin1'))

  let section = ''
  let variable = ''
  /** What the pairs are about now, such as `LTYPE` or `LINE`. */
  let record = ''
  let handle = ''
  let own: Own = {}
  let content = ''
  /** The first part of an object is the same for every kind. The same numbers mean something else after it. */
  let common = false
  /** What is left belongs to an object inside this one. */
  let nested = false
  /** A block's texts come after it, as records of their own. */
  let block = ''
  let field: BlockText & { flags: number } = { tag: '', value: '', flags: 0 }
  let style = new Map<number, string>()

  const finishStyle = () => {
    const number = (code: number) => Number(style.get(code)) || 0
    const scale = number(DIM.scale) || 1
    const found: DimStyle = {
      name: decode(style.get(DIM.name) ?? ''),
      height: number(DIM.height) * scale,
      decimals: Math.min(MAX_DECIMALS, Math.max(0, number(DIM.decimals))),
      comma: number(DIM.point) === COMMA,
      ...(number(DIM.level) === 1 && { isLevel: true }),
    }
    if (found.name !== '' && found.height > 0) result.dimStyles.push(found)
  }
  const finish = () => {
    if (record === 'DIMSTYLE') finishStyle()
    if (section !== 'ENTITIES' || handle === '') return
    if (record === 'INSERT') block = handle
    if (record === 'ATTRIB') {
      const { tag, value, flags } = field
      const fields = result.own[block]?.fields ?? []
      const name = decode(tag)
      // A change names the tag, so a second text with the same one cannot be reached.
      if (name === '' || flags & CONSTANT || fields.some((known) => known.tag === name)) return
      result.own[block] = { ...result.own[block], fields: [...fields, { tag: name, value: letters(decode(value)) }] }
      return
    }
    if (record === 'TEXT') own.text = letters(decode(content))
    if (record === 'MTEXT') {
      const text = plainText(decode(content))
      if (text === null) own.styled = true
      else own.text = text
    }
    if (Object.keys(own).length > 0) result.own[handle] = own
  }
  const entityPair = (code: number, value: string) => {
    if (nested) return
    if (code === 5 && handle === '') handle = value.trim()
    else if (code === 100) common = value.trim() === 'AcDbEntity'
    else if (code === 101) nested = true
    else if (record === 'ATTRIB') {
      if (code === 1) field.value = value
      else if (code === 2) field.tag = value.trim()
      else if (code === 70) field.flags = Number(value)
    }
    else if ((code === 1 || code === 3) && (record === 'TEXT' || record === 'MTEXT')) content += value
    else if (!common) return
    else if (code === 62 && own.color === undefined && Number(value) !== BY_LAYER.color) own.color = Number(value)
    else if (code === 420) own.color = `#${Number(value).toString(16).padStart(6, '0')}`
    else if (code === 6 && value.trim().toLowerCase() !== 'bylayer') own.lineType = decode(value)
    else if (code === 370 && Number(value) !== BY_LAYER.weight) own.weight = Number(value)
  }

  return {
    /** Returns false when nothing after this pair matters. */
    take: (code: number, value: string): boolean => {
      if (code === 0) {
        finish()
        if (section === 'ENTITIES' && value.trim() === 'ENDSEC') return false
        record = value.trim()
        if (record === 'SECTION') section = ''
        handle = ''
        own = {}
        content = ''
        common = true
        nested = false
        field = { tag: '', value: '', flags: 0 }
        style = new Map()
        // Some variables in the header use the number 2 too, so only the first one is the name.
      } else if (code === 2 && record === 'SECTION' && section === '') section = value.trim()
      else if (section === 'ENTITIES') entityPair(code, value)
      else if (section === 'HEADER') {
        if (code === 9) variable = value.trim()
        else if (variable === '$ACADVER') version = value.trim()
        else if (variable === '$DWGCODEPAGE') page = value.trim().toUpperCase()
        else if (variable === '$LWDISPLAY') result.showWeights = value.trim() === '1'
        else if (variable === '$MEASUREMENT') result.inchPatterns = value.trim() === '0'
        else if (variable === '$DIMSTYLE') result.dimStyle = decode(value)
      } else if (record === 'DIMSTYLE') {
        if (!style.has(code)) style.set(code, value)
      } else if (record === 'LTYPE' && code === 2) result.lineTypes.push(decode(value))
      return true
    },
    result,
  }
}
