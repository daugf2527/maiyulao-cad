import type { Own, Properties } from '../../shared/types.ts'

/** Files before AutoCAD 2007 use one of these for their text. Newer ones use UTF-8. */
const CODE_PAGES: Record<string, string> = { ANSI_932: 'shift_jis', ANSI_936: 'gbk', ANSI_949: 'euc-kr', ANSI_950: 'big5', ANSI_874: 'windows-874' }
const FIRST_UTF8 = 'AC1021'

/** What DXF writes when an object follows its layer. */
const BY_LAYER = { color: 256, weight: -1 }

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
  const result: Properties = { showWeights: false, lineTypes: [], own: {} }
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

  const finish = () => {
    if (section !== 'ENTITIES' || handle === '') return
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
        // Some variables in the header use the number 2 too, so only the first one is the name.
      } else if (code === 2 && record === 'SECTION' && section === '') section = value.trim()
      else if (section === 'ENTITIES') entityPair(code, value)
      else if (section === 'HEADER') {
        if (code === 9) variable = value.trim()
        else if (variable === '$ACADVER') version = value.trim()
        else if (variable === '$DWGCODEPAGE') page = value.trim().toUpperCase()
        else if (variable === '$LWDISPLAY') result.showWeights = value.trim() === '1'
      } else if (record === 'LTYPE' && code === 2) result.lineTypes.push(decode(value))
      return true
    },
    result,
  }
}
