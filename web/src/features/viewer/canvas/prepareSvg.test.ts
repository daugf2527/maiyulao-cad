import assert from 'node:assert/strict'
import { test } from 'node:test'
import { JSDOM } from 'jsdom'
import { prepareSvg } from './prepareSvg.ts'

const { window } = new JSDOM('')
Object.assign(globalThis, { DOMParser: window.DOMParser, document: window.document })

const SVG = 'xmlns="http://www.w3.org/2000/svg"'
const clean = (inside: string, root = '') => prepareSvg(`<svg ${SVG} viewBox="0 0 9 9" ${root}>${inside}</svg>`, 'light')
const refused = { code: 'BAD_PICTURE' }

test('the outer element is cleaned like every other one', () => {
  const svg = clean('<g/>', 'onload="alert(1)" onclick="alert(1)" style="background:url(https://evil.example)" href="https://evil.example" class="x"')
  assert.deepEqual(svg.getAttributeNames().sort(), ['aria-hidden', 'preserveAspectRatio', 'viewBox', 'xmlns'])
})

test('nothing can run code or load something from the web', () => {
  const svg = clean(`
    <script>alert(1)</script><style>@import url(https://evil.example)</style>
    <image href="https://evil.example/a.png"/><use href="https://evil.example/a.svg#b"/><a href="javascript:alert(1)"><path d="M0 0"/></a>
    <foreignObject><img xmlns="http://www.w3.org/1999/xhtml" src="x" onerror="alert(1)"/></foreignObject>
    <animate attributeName="href" to="javascript:alert(1)"/><set attributeName="onclick" to="alert(1)"/>
    <path xmlns="http://www.w3.org/1999/xhtml" d="M0 0"/>
    <g data-layer="A" onclick="alert(1)" ONCLICK="alert(1)" xmlns:xlink="http://www.w3.org/1999/xlink" xlink:href="https://evil.example">
      <path d="M1 1" style="fill:url(https://evil.example)" tabindex="0" onfocus="alert(1)"/>
    </g>`)
  assert.deepEqual([...svg.querySelectorAll('*')].map((element) => element.localName), ['g', 'path'])
  assert.deepEqual(svg.querySelector('g')!.getAttributeNames(), ['data-layer'])
  assert.deepEqual(svg.querySelector('path')!.getAttributeNames(), ['d'])
})

test('no attribute can point outside the drawing', () => {
  const outside = [
    'url(https://evil.example/#a)', 'url("https://evil.example/#a")', "url('//evil.example#a')", 'URL(https://evil.example)', 'u\\72l(https://evil.example)',
    'url(#a) url(https://evil.example)', 'image-set("https://evil.example/a.png" 1x)', 'src("https://evil.example")', 'var(--a)', 'url(data:image/svg+xml,x)',
  ]
  const names = ['fill', 'stroke', 'clip-path', 'mask', 'filter', 'marker', 'marker-start', 'marker-mid', 'marker-end', 'cursor']
  for (const name of names) {
    for (const value of outside) {
      const path = clean(`<path d="M0 0" ${name}="${value.replaceAll('"', '&quot;')}"/>`).querySelector('path')!
      assert.deepEqual(path.getAttributeNames(), ['d'], `${name}=${value}`)
    }
  }
})

test('a broken picture is refused, also when the browser shows a part of it', () => {
  const error = '<parsererror xmlns="http://www.w3.org/1999/xhtml">This page contains errors</parsererror>'
  for (const broken of [
    `<svg ${SVG}><path d="M0 0"></svg>`, `<svg ${SVG}><g>`, `<svg ${SVG}/><svg ${SVG}/>`, '', 'not a picture',
    // What Chrome and Safari make of a broken file.
    `<svg ${SVG}>${error}<path d="M0 0"/></svg>`,
    '<svg><path d="M0 0"/></svg>', '<html xmlns="http://www.w3.org/1999/xhtml"/>', '<svg xmlns="http://www.w3.org/1999/xhtml"/>',
  ]) assert.throws(() => prepareSvg(broken, 'light'), refused, broken)
})

test('keeps everything that the CLI draws with', () => {
  const svg = clean(`<rect width="9" height="9" fill="#ffffff"/>
    <defs><clipPath id="clip-1"><path d="M0 0" clip-rule="evenodd"/></clipPath></defs>
    <g data-layer="墙 &amp; &lt;A&gt;" fill="none" stroke-linecap="round" stroke-linejoin="round">
      <path d="M0 0L1 1" stroke="#808080" stroke-width="0.95" stroke-dasharray="1 2" stroke-opacity="0.5" clip-path="url(#clip-1)"/>
      <path d="M0 0L1 1" stroke="none" fill="#808080" fill-rule="evenodd" fill-opacity="0.5"/>
      <circle cx="1" cy="2" r="3" stroke="#808080" stroke-width="40"/>
      <text x="1" y="2" font-size="3" fill="#808080" stroke="none" text-anchor="middle" font-family="Noto Sans CJK SC, sans-serif"
        textLength="5" lengthAdjust="spacingAndGlyphs" text-decoration="underline" transform="rotate(-90 1 2)" xml:space="preserve">A &lt;b&gt;</text>
    </g>`)
  // The first shape was only the page behind the drawing.
  assert.deepEqual([...svg.querySelectorAll('*')].map((element) => element.localName), ['defs', 'clipPath', 'path', 'g', 'path', 'path', 'circle', 'text'])
  assert.equal(svg.querySelector('g')!.getAttribute('data-layer'), '墙 & <A>')
  const [thin, fill] = svg.querySelectorAll('g path')
  assert.deepEqual(thin!.getAttributeNames(), [
    'd', 'stroke', 'stroke-width', 'stroke-dasharray', 'stroke-opacity', 'clip-path', 'class', 'vector-effect',
  ])
  assert.deepEqual(fill!.getAttributeNames(), ['d', 'stroke', 'fill', 'fill-rule', 'fill-opacity'])
  assert.deepEqual(svg.querySelector('circle')!.getAttributeNames(), ['cx', 'cy', 'r', 'stroke', 'stroke-width'])
  const text = svg.querySelector('text')!
  assert.equal(text.getAttributeNames().length, 12)
  assert.equal(text.textContent, 'A <b>')
})
