import assert from 'node:assert/strict'
import { test } from 'node:test'
import { HATCH_PATTERNS } from '../../shared/types.ts'
import { formatFor } from '../lib/format.ts'
import { en } from './en.ts'
import { LANGUAGES, pickLanguage } from './languages.ts'
import { ja } from './ja.ts'
import { ko } from './ko.ts'
import { ru } from './ru.ts'
import { zhCN } from './zh-CN.ts'

/** Every message as text. Functions get sample values, so their sentences are checked too. */
function texts(value: unknown, path = ''): [string, string][] {
  if (typeof value === 'function') return [[path, String(value(2, 'b'))]]
  if (typeof value === 'string') return [[path, value]]
  return Object.entries(value as object).flatMap(([key, child]) => texts(child, path ? `${path}.${key}` : key))
}

test('every language has text for every message', () => {
  const wanted = texts(en).map(([path]) => path).sort()
  for (const [code, { messages }] of Object.entries(LANGUAGES)) {
    const found = texts(messages)
    assert.deepEqual(found.map(([path]) => path).sort(), wanted, code)
    for (const [path, text] of found) assert.notEqual(text.trim(), '', `${code} ${path}`)
  }
})

test('no English was left behind in the Chinese text', () => {
  const sameInBoth = new Set(['export.pdf', 'export.svg', 'tools.withKeys', ...HATCH_PATTERNS.filter((name) => name.startsWith('ANSI')).map((name) => `options.${name}`)])
  const left = texts(zhCN).filter(([path, text]) => !sameInBoth.has(path) && !/\p{Script=Han}/u.test(text))
  assert.deepEqual(left, [])
})

test('no English was left behind in the Japanese, Korean and Russian text', () => {
  /** Names, sizes and AutoCAD's own ByLayer / ByBlock stay as they are. */
  const sameInAll = new Set(['page.title', 'start.newSize.mm', 'start.newSize.in', 'selection.id', 'properties.byLayer', 'properties.byBlock', 'export.pdf', 'export.svg', 'tools.withKeys', ...HATCH_PATTERNS.filter((name) => name.startsWith('ANSI')).map((name) => `options.${name}`)])
  const scripts = [
    ['ja', ja, /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u],
    ['ko', ko, /\p{Script=Hangul}/u],
    ['ru', ru, /\p{Script=Cyrillic}/u],
  ] as const
  for (const [code, messages, script] of scripts) {
    const left = texts(messages).filter(([path, text]) => !sameInAll.has(path) && !script.test(text))
    assert.deepEqual(left, [], code)
  }
})

test('picks the saved language, then the browser language, then English', () => {
  assert.equal(pickLanguage('en', ['zh-CN']), 'en')
  assert.equal(pickLanguage(null, ['zh-TW', 'en']), 'zh-CN')
  assert.equal(pickLanguage(null, ['ms-MY', 'en-GB', 'zh-CN']), 'en')
  assert.equal(pickLanguage('toString', ['de']), 'en')
  assert.equal(pickLanguage(null, ['ja-JP']), 'ja')
  assert.equal(pickLanguage(null, ['ko-KR']), 'ko')
  assert.equal(pickLanguage(null, ['ru-RU', 'en']), 'ru')
  assert.equal(pickLanguage(null, ['fr-CA']), 'fr')
})

test('reads what the CLI says about a change', () => {
  const [english, chinese] = [formatFor(en), formatFor(zhCN)]
  assert.equal(english.changeDetail("text: '8000' -> '8500'"), 'Text: 8000 → 8500')
  assert.equal(chinese.changeDetail("text: '8000' -> '8500'"), '文字：8000 → 8500')
  assert.equal(chinese.changeDetail("layer: 'A' -> 'B'"), '图层：A → B')
  assert.equal(chinese.changeDetail("text: 'one\ntwo' -> 'three'"), '文字：one\ntwo → three')
  assert.equal(chinese.changeDetail('text height changed'), '文字高度有变化')
  assert.equal(chinese.changeDetail('geometry shifted/resized'), '位置或大小有变化')
  assert.equal(english.changeDetail('something new'), 'Something new')
})

test('never guesses a unit, in any language', () => {
  const metres = { name: 'Millimeters', to_meters: 0.001 }
  assert.equal(formatFor(en).length(1500, metres), '1.50 m')
  assert.equal(formatFor(en).length(150, metres), '150 mm')
  assert.equal(formatFor(en).area(15_000, metres), '15,000 mm²')
  assert.equal(formatFor(en).area(2_500_000, metres), '2.50 m²')
  assert.equal(formatFor(en).area(3), '3.00 units²')
  assert.equal(formatFor(zhCN).length(1500, metres), '1.50 m')
  assert.equal(formatFor(zhCN).length(1500), '1,500.00 单位')
})

test('shows a code it does not know as the CLI wrote it', () => {
  assert.equal(formatFor(zhCN).finding({ code: 'NEW_CODE', count: 1, message: 'New.' }), 'New.')
  assert.equal(formatFor(zhCN).finding({ code: 'MISSING_XREFS', count: 2, message: '' }), '找不到 2 个外部参照。')
  assert.equal(formatFor(zhCN).entityName('XLINE'), 'Xline')
})
