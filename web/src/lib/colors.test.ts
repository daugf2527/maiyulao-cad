import assert from 'node:assert/strict'
import { test } from 'node:test'
import { aciColor, aciHex, softenColor } from './colors.ts'

test("knows AutoCAD's colour numbers", () => {
  assert.deepEqual([1, 3, 5, 10, 50, 90, 170, 250].map(aciHex), ['#ff0000', '#00ff00', '#0000ff', '#ff0000', '#ffff00', '#00ff00', '#0000ff', '#3a3a3a'])
  assert.equal(aciHex(11), '#ff7f7f')
  assert.equal(aciColor(7, 'dark'), softenColor('#e8ecf2', 'dark'))
  assert.notEqual(aciColor(7, 'dark'), aciColor(7, 'light'))
})

test("matches the CLI's picture, where dark and very bright colours are easier to see", () => {
  const cli = { dark: { 5: '#5757ff', 12: '#d52b2b', 14: '#b84d4d', 16: '#ab5757', 52: '#cccc00' }, light: { 2: '#cbcb00', 3: '#00e400', 16: '#7f0000' } }
  for (const theme of ['dark', 'light'] as const) {
    for (const [index, hex] of Object.entries(cli[theme])) assert.equal(aciColor(Number(index), theme), softenColor(hex, theme), index)
  }
})
