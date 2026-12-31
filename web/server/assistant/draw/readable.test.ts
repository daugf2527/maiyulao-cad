import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { DimStyle } from '../../../shared/types.ts'
import { hasLevelNumbers, readable } from './readable.ts'

const style = (name: string, height: number, decimals = 5): DimStyle => ({ name, height, decimals, comma: false })
const styleFor = (size: number, textHeight: number, ...dimStyles: DimStyle[]) => {
  const { style: { name, height, decimals }, isNew } = readable(dimStyles[0]!, size, { dimStyles, textHeight })
  return [name, height, decimals, isNew]
}

test('a style whose text can be read stays, whatever its number looks like', () => {
  assert.deepEqual(styleFor(4000, 300, style('Plan', 100)), ['Plan', 100, 5, false])
})

test('text for paper gets a new style, with no more decimals than the size needs', () => {
  assert.deepEqual(styleFor(4000, 300, style('Standard', 2.5)), ['DIM_300', 300, 0, true])
  assert.deepEqual(styleFor(120, 10, style('Architectural', 0.125)), ['DIM_10', 10, 0, true])
  assert.deepEqual(styleFor(36.5, 10, style('Architectural', 0.125)), ['DIM_10_1', 10, 1, true])
  assert.deepEqual(styleFor(100 / 3, 10, style('Architectural', 0.125)), ['DIM_10_3', 10, 3, true])
  // In metres a whole number is not enough, because the next change can be 5 cm.
  assert.deepEqual(styleFor(4, 0.3, style('Standard', 0.0025)), ['DIM_0.3_2', 0.3, 2, true])
})

test('another style of the drawing comes before a new one, when it shows the whole number', () => {
  assert.deepEqual(styleFor(4000, 300, style('Standard', 2.5), style('Big', 5000), style('Plan', 250)), ['Plan', 250, 5, false])
  assert.deepEqual(styleFor(36.5, 10, style('Standard', 0.1), style('DIM_10', 10, 0)), ['DIM_10_1', 10, 1, true])
})

test('a new style never takes the name of one that is there', () => {
  assert.deepEqual(styleFor(4000, 300, style('Standard', 2.5), style('dim_300', 20)), ['DIM_300-2', 300, 0, true])
})

test('a new style takes the look of "Standard" in whatever case the drawing writes its name', () => {
  const upper: DimStyle = { ...style('STANDARD', 2.5), comma: true, isLevel: true }
  assert.deepEqual(readable(upper, 4000, { dimStyles: [upper], textHeight: 300 }), { style: { name: 'DIM_300', height: 300, decimals: 0, comma: true, isLevel: true }, isNew: true })
  const paper = style('Paper', 2.5)
  assert.deepEqual(readable(paper, 4000, { dimStyles: [paper, upper], textHeight: 300 }).style, { name: 'DIM_300', height: 300, decimals: 0, comma: true, isLevel: true })
  // Without any "Standard" the CLI's own plain one is used.
  assert.deepEqual(readable(paper, 4000, { dimStyles: [paper, { ...upper, name: 'Standard 2' }], textHeight: 300 }).style, { name: 'DIM_300', height: 300, decimals: 0, comma: false })
})

test('the AI hears of level numbers when the drawing writes the name of its style in another case', () => {
  const level: DimStyle = { ...style('Standard', 300), isLevel: true }
  assert.equal(hasLevelNumbers({ dimStyles: [level], dimStyle: 'STANDARD' }, 300), true)
  assert.equal(hasLevelNumbers({ dimStyles: [level], dimStyle: 'Standard 2' }, 300), false)
  // A paper style that is too small takes the look of "STANDARD" for its new one.
  assert.equal(hasLevelNumbers({ dimStyles: [style('paper', 2.5), { ...level, name: 'STANDARD', height: 2.5 }], dimStyle: 'PAPER' }, 300), true)
})

test('the AI hears of level numbers for the style that a size really gets', () => {
  const level = (one: DimStyle): DimStyle => ({ ...one, isLevel: true })
  const isLevel = (textHeight: number, ...dimStyles: DimStyle[]) => hasLevelNumbers({ dimStyles, dimStyle: dimStyles[0]?.name ?? '' }, textHeight)
  assert.equal(isLevel(300, level(style('Standard', 250))), true)
  assert.equal(isLevel(300, style('Standard', 250)), false)
  // Too small to read, so a new style comes from "Standard", or another one of the drawing takes its place.
  assert.equal(isLevel(300, style('Paper', 2.5), level(style('Standard', 2.5))), true)
  assert.equal(isLevel(300, level(style('Standard', 2.5)), style('Plan', 250)), false)
  // Only a size with many decimals gets the new one here.
  assert.equal(isLevel(0.2, level(style('Standard', 0.0025)), style('Plan', 0.2, 2)), true)
  assert.equal(isLevel(300), false)
})
