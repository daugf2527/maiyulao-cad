import assert from 'node:assert/strict'
import { test } from 'node:test'
import { softenColor } from '../../../lib/colors.ts'
import { decodeXml, parseSvgDisplayList, pathBbox, validateSvgEnvelope } from './svgDisplayList.ts'

const SVG = 'xmlns="http://www.w3.org/2000/svg"'

test('validateSvgEnvelope rejects malformed or non-SVG payloads', () => {
  for (const bad of ['', '<html></html>', `<svg ${SVG}><parsererror/></svg>`, '<svg></svg>', `<svg ${SVG}>`]) {
    assert.throws(() => validateSvgEnvelope(bad), (err: unknown) => err instanceof Error && 'code' in err && err.code === 'BAD_PICTURE', bad)
  }
  validateSvgEnvelope(`<svg ${SVG} viewBox="0 0 10 10"></svg>`)
})

test('decodeXml handles named and numeric XML entities', () => {
  assert.equal(decodeXml('墙 &amp; &lt;A&gt; &quot;1&quot; &apos;2&apos; &#65; &#x42;'), '墙 & <A> "1" \'2\' A B')
})

test('parseSvgDisplayList strips untrusted tags, skips background rect, unescapes layers, and keeps clip chains', () => {
  const source = `<?xml version="1.0" encoding="UTF-8"?>
<svg ${SVG} viewBox="0 0 100 100" width="100" height="100">
<defs>
  <clipPath id="c1"><path d="M0 0 H50 V50 H0 Z"/></clipPath>
  <clipPath id="c2" clip-path="url(#c1)" clip-rule="evenodd"><path clip-rule="evenodd" d="M5 5 H45 V45 H5 Z"/></clipPath>
</defs>
<rect width="100" height="100" fill="#000000"/>
<script>alert(1)</script>
<g data-layer="墙 &amp; &lt;A&gt;" fill="none" stroke-linecap="round" stroke-linejoin="round">
  <path d="M10 10 L40 30" stroke="#ffffff" stroke-width="0.95" clip-path="url(#c2)"/>
  <circle cx="20" cy="25" r="5" stroke="#ff0000" stroke-width="3.0" onclick="alert(1)"/>
  <text x="12" y="18" font-size="6.0" fill="#00ff00" text-anchor="middle" textLength="20" text-decoration="underline" transform="rotate(90 12 18)">A &amp; B</text>
  <rect x="2" y="2" width="10" height="10" fill="#0000ff"/>
  <path d="M0 0 L10 10" stroke="javascript:alert(1)" stroke-width="1"/>
</g>
</svg>`
  const parsed = parseSvgDisplayList(source, 'dark')
  assert.equal(parsed.clips.length, 2)
  assert.equal(parsed.clips[1]!.parent, 'c1')
  assert.equal(parsed.clips[1]!.rule, 'evenodd')
  assert.equal(parsed.items.length, 5)

  const path = parsed.items[0]!
  assert.equal(path.kind, 'path')
  assert.equal(path.layer, '墙 & <A>')
  assert.equal(path.clip, 'c2')
  assert.equal(path.isWeight, true)
  assert.equal(path.nonScaling, true)
  assert.deepEqual(path.bbox, [10, 10, 40, 30])

  const circle = parsed.items[1]!
  assert.equal(circle.kind, 'circle')
  assert.equal(circle.isWeight, false)
  assert.equal(circle.nonScaling, false)
  assert.deepEqual(circle.bbox, [12, 17, 28, 33])

  const text = parsed.items[2]!
  assert.equal(text.kind, 'text')
  assert.equal(text.text, 'A & B')
  assert.equal(text.align, 'center')
  assert.equal(text.textLength, 20)
  assert.equal(text.underline, true)
  assert.equal(text.rotDeg, 90)

  const innerRect = parsed.items[3]!
  assert.equal(innerRect.kind, 'rect')
  assert.equal(innerRect.fill, softenColor('#0000ff', 'dark'))

  const badColor = parsed.items[4]!
  assert.equal(badColor.kind, 'path')
  assert.equal(badColor.stroke, null)
})

test('pathBbox bounds M/L/H/V/relative/arc commands', () => {
  assert.deepEqual(pathBbox('M10 20 l30 -5 H50 v25 Z'), [10, 15, 50, 40])
  const arc = pathBbox('M0 10 A10 10 0 0 1 20 10')
  assert.ok(arc[0] <= -10 && arc[1] <= 0 && arc[2] >= 30 && arc[3] >= 20)
})
