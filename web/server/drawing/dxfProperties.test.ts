import assert from 'node:assert/strict'
import { test } from 'node:test'
import { plainText, propertyReader } from './dxfProperties.ts'

const latin = (text: string) => Buffer.from(text, 'utf8').toString('latin1')
const HEADER: [number, string][] = [
  [0, 'SECTION'], [2, 'HEADER'], [9, '$ACADVER'], [1, 'AC1032'], [9, '$UCSBASE'], [2, 'x'], [9, '$LWDISPLAY'], [290, '     1'], [0, 'ENDSEC'],
]
const read = (...pairs: [number, string][]) => {
  const { take, result } = propertyReader()
  for (const [code, value] of pairs) if (!take(code, value)) break
  return result
}
const entities = (...pairs: [number, string][]) =>
  read(...HEADER, [0, 'SECTION'], [2, 'ENTITIES'], ...pairs, [0, 'ENDSEC'], [0, 'SECTION'], [2, 'OBJECTS'], [0, 'LINE'], [5, 'FF'], [62, '1']).own
const object = (type: string, handle: string, ...rest: [number, string][]): [number, string][] => [[0, type], [5, handle], [100, 'AcDbEntity'], ...rest]

test('reads the names of the line types and whether line weights are shown', () => {
  const { showWeights, lineTypes } = read(
    ...HEADER, [0, 'SECTION'], [2, 'TABLES'], [0, 'TABLE'], [2, 'LTYPE'], [0, 'LTYPE'], [100, 'AcDbLinetypeTableRecord'], [2, latin('点划线')], [3, 'x'], [0, 'LAYER'], [2, 'Walls'],
  )
  assert.deepEqual([showWeights, lineTypes], [true, ['点划线']])
})

test('leaves out what an object takes from its layer', () => {
  assert.deepEqual(entities(...object('LINE', 'A', [8, 'Walls'], [6, 'ByLayer'], [62, '   256'], [370, '    -1'])), {})
  assert.deepEqual(entities(...object('LINE', 'A', [6, 'HIDDEN'], [62, '     1'], [370, '    50']), ...object('CIRCLE', 'B', [62, '0'], [420, '255'])), {
    A: { lineType: 'HIDDEN', color: 1, weight: 50 }, B: { color: '#0000ff' },
  })
})

test('numbers after the common part of an object mean something else', () => {
  assert.deepEqual(entities(...object('HATCH', 'A', [100, 'AcDbHatch'], [62, '3'], [5, 'B'], [370, '20'])), {})
})

test('reads text, and knows when it has its own formatting', () => {
  const texts = entities(
    ...object('TEXT', 'A', [100, 'AcDbText'], [1, '%%c50']),
    ...object('MTEXT', 'B', [100, 'AcDbMText'], [3, 'one\\Ptw'], [1, 'o \\{3\\}'], [101, 'Embedded Object'], [1, 'x']),
    ...object('MTEXT', 'C', [100, 'AcDbMText'], [1, '{\\fArial|b1;bold}']),
  )
  assert.deepEqual(texts, { A: { text: '%%c50' }, B: { text: 'one\ntwo {3}' }, C: { styled: true } })
})

test('older files keep their text in the code page of their country', () => {
  const { take, result } = propertyReader()
  const bytes = Buffer.from([0xc7, 0xbd]).toString('latin1')
  for (const [code, value] of [
    [0, 'SECTION'], [2, 'HEADER'], [9, '$ACADVER'], [1, 'AC1015'], [9, '$DWGCODEPAGE'], [3, 'ansi_936'], [0, 'ENDSEC'],
    [0, 'SECTION'], [2, 'ENTITIES'], ...object('TEXT', 'A', [1, `${bytes}\\U+4E2D`]), [0, 'ENDSEC'],
  ] as [number, string][]) take(code, value)
  assert.equal(result.own.A?.text, '墙中')
})

test('a backslash that was typed is not a code', () => {
  assert.equal(plainText('C:\\\\Plans\\Pend'), 'C:\\Plans\nend')
  assert.equal(plainText('one^Jtwo^Ithree 2^ 3'), 'one\ntwo three 2^3')
  assert.equal(plainText('a\\S1/2;'), null)
})

test('reads the dimension styles with their scale, and which one is in use', () => {
  const { dimStyles, dimStyle } = read(
    [0, 'SECTION'], [2, 'HEADER'], [9, '$DIMSTYLE'], [2, 'Plan 100'], [0, 'ENDSEC'],
    [0, 'SECTION'], [2, 'TABLES'], [0, 'DIMSTYLE'], [105, '1F'], [2, 'Plan 100'], [40, '100.0'], [41, '2.5'], [140, '3.5'], [271, '     0'], [278, '    44'],
    [0, 'DIMSTYLE'], [2, 'Annotative'], [40, '0.0'], [73, '     1'], [41, '2.5'], [140, '2.5'], [271, '2'], [0, 'ENDTAB'],
  )
  assert.equal(dimStyle, 'Plan 100')
  assert.deepEqual(dimStyles, [{ name: 'Plan 100', height: 350, decimals: 0, comma: true }, { name: 'Annotative', height: 2.5, decimals: 2, comma: false, isLevel: true }])
})

test('text is level for any value other than 0, as acadrust reads DIMTIH', () => {
  const level = (value: string) => read([0, 'SECTION'], [2, 'TABLES'], [0, 'DIMSTYLE'], [2, 'A'], [140, '1'], [73, value], [0, 'ENDTAB']).dimStyles[0]?.isLevel
  assert.deepEqual(['0', '  0', '-0', '1', '2', '-1', 'x', ''].map(level), [undefined, undefined, undefined, true, true, true, undefined, undefined])
})

test('a damaged number of decimals stays within what can be written', () => {
  const decimals = (value: string) => read([0, 'SECTION'], [2, 'TABLES'], [0, 'DIMSTYLE'], [2, 'A'], [140, '1'], [271, value], [0, 'ENDTAB']).dimStyles[0]?.decimals
  assert.deepEqual(['-1', '3', '30000', 'x'].map(decimals), [0, 3, 8, 0])
})

test('the texts of a block belong to the block, without those that never change', () => {
  const field = (handle: string, tag: string, value: string, flags = 0): [number, string][] =>
    [...object('ATTRIB', handle, [100, 'AcDbText'], [1, value], [100, 'AcDbAttribute'], [2, tag], [70, `     ${flags}`])]
  assert.deepEqual(entities(...object('INSERT', 'A', [62, '1'], [100, 'AcDbBlockReference'], [2, 'TITLE']), ...field('B', 'DATE', '2026'), ...field('C', 'LOGO', 'x', 2), ...field('D', 'NOTE', '', 8), [0, 'SEQEND'], [5, 'E']), {
    A: { color: 1, fields: [{ tag: 'DATE', value: '2026' }, { tag: 'NOTE', value: '' }] },
  })
})
