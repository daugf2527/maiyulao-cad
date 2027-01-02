import { IMAGE_TYPES, MAX_FILE_BYTES, MAX_FILE_TEXT, type ChatFile } from '../../../shared/chat.ts'

/** A file on a question. `size` is in bytes, as it is sent. `preview` is a small copy of a picture. */
export type Attached = ChatFile & { id: string; size: number; preview?: string }
export type FileProblem = 'office' | 'drawing' | 'kind' | 'broken' | 'tooBig' | 'tooLong' | 'tooMany' | 'noPdf'

export class FileError extends Error {
  readonly code: FileProblem

  constructor(code: FileProblem) {
    super(code)
    this.code = code
  }
}

const OFFICE = /\.(?:docx?|xlsx?|xlsm|pptx?|odt|ods|odp|pages|numbers|key)$/i
const DRAWING = /\.(?:dwg|dxf)$/i
/** The AI makes larger pictures smaller anyway. */
const MAX_SIDE = 2000
const PREVIEW_SIDE = 320
/** A larger one is sent as JPEG. */
const MAX_PNG = 3 * 1024 * 1024
/** What can still be opened to make it smaller. */
const MAX_PICTURE = 60 * 1024 * 1024

const base64Of = (blob: Blob) =>
  new Promise<string>((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result).split(',')[1] ?? '')
    reader.onerror = () => reject(new FileError('broken'))
    reader.readAsDataURL(blob)
  })

function draw(picture: ImageBitmap, most: number, ground?: string) {
  const scale = Math.min(1, most / Math.max(picture.width, picture.height))
  const canvas = document.createElement('canvas')
  canvas.width = Math.max(1, Math.round(picture.width * scale))
  canvas.height = Math.max(1, Math.round(picture.height * scale))
  const context = canvas.getContext('2d')
  if (!context) throw new FileError('broken')
  if (ground) {
    context.fillStyle = ground
    context.fillRect(0, 0, canvas.width, canvas.height)
  }
  context.imageSmoothingQuality = 'high'
  context.drawImage(picture, 0, 0, canvas.width, canvas.height)
  return canvas
}

const blobOf = (canvas: HTMLCanvasElement, type: string) =>
  new Promise<Blob>((resolve, reject) => canvas.toBlob((blob) => (blob ? resolve(blob) : reject(new FileError('broken'))), type, 0.9))

/** Always drawn again, which also leaves out what a camera adds, such as the place. */
async function readPicture(file: File): Promise<Omit<Attached, 'id' | 'name'>> {
  if (file.size > MAX_PICTURE) throw new FileError('tooBig')
  // Fails for a kind that this browser cannot show, such as HEIC outside Safari.
  const picture = await createImageBitmap(file).catch(() => Promise.reject(new FileError('kind')))
  try {
    let blob = file.type === 'image/jpeg' ? null : await blobOf(draw(picture, MAX_SIDE), 'image/png')
    if (!blob || blob.size > MAX_PNG) blob = await blobOf(draw(picture, MAX_SIDE, '#fff'), 'image/jpeg')
    const type = IMAGE_TYPES.find((one) => one === blob.type)
    if (!type) throw new FileError('broken')
    return { type, size: blob.size, data: await base64Of(blob), preview: draw(picture, PREVIEW_SIDE, '#fff').toDataURL('image/jpeg', 0.8) }
  } finally {
    picture.close()
  }
}

/**
 * For bytes that are not UTF-8. Both encodings can read nearly anything, so this counts the bytes above ASCII: in Chinese
 * text most of them are pairs for the common characters and signs of GB 2312, and in Western text a letter stands alone.
 */
function isChinese(bytes: Uint8Array): boolean {
  let [common, other] = [0, 0]
  for (let i = 0; i < bytes.length; i++) {
    const lead = bytes[i]!
    if (lead < 0x80) continue
    const isPair = (bytes[i + 1] ?? 0) >= 0xa1
    if (isPair && ((lead >= 0xa1 && lead <= 0xa3) || (lead >= 0xb0 && lead <= 0xd7))) common++
    else other++
    if (isPair) i++
  }
  return common > other
}

/** Null when the bytes are not text. Tables from an older Excel are not in UTF-8. */
export function textOf(bytes: Uint8Array): string | null {
  const isWide = (bytes[0] === 0xff && bytes[1] === 0xfe) || (bytes[0] === 0xfe && bytes[1] === 0xff)
  if (!isWide && bytes.includes(0)) return null
  for (const encoding of isWide ? [bytes[0] === 0xff ? 'utf-16le' : 'utf-16be'] : ['utf-8', isChinese(bytes) ? 'gb18030' : 'windows-1252']) {
    try {
      const text = new TextDecoder(encoding, { fatal: true }).decode(bytes)
      // Text has no control characters but these.
      return /[^\P{Cc}\t\n\r\f]/u.test(text) ? null : text
    } catch {
      // Not in this encoding.
    }
  }
  return null
}

/**
 * Whether a paste means its files. A file copied in a file manager can come with its name as text. Cells and formatted
 * words come with a picture of themselves and other text, and then the words are meant.
 */
export function pastesFiles(files: ArrayLike<{ name: string }>, text: string): boolean {
  const names = new Set(Array.from(files, ({ name }) => name.normalize('NFC')))
  return names.size > 0 && text.normalize('NFC').split(/[\r\n]+/).every((line) => !line || names.has(line))
}

/** Makes a file ready for the AI. Throws a `FileError` that the page can explain. `pdf`: the AI program reads PDFs. */
export async function readFile(file: File, { pdf = true } = {}): Promise<Omit<Attached, 'id'>> {
  const { name, size } = file
  if (OFFICE.test(name)) throw new FileError('office')
  if (DRAWING.test(name)) throw new FileError('drawing')
  if (file.type.startsWith('image/') && file.type !== 'image/svg+xml') return { name, ...(await readPicture(file)) }
  if (size > MAX_FILE_BYTES) throw new FileError('tooBig')
  const bytes = new Uint8Array(await file.arrayBuffer().catch((): never => {
    throw new FileError('broken')
  }))
  if (new TextDecoder('latin1').decode(bytes.subarray(0, 5)) === '%PDF-') {
    if (!pdf) throw new FileError('noPdf')
    return { name, type: 'application/pdf', size, data: await base64Of(file) }
  }
  const text = textOf(bytes)
  if (text === null) throw new FileError('kind')
  if (!text.trim()) throw new FileError('broken')
  if (text.length > MAX_FILE_TEXT) throw new FileError('tooLong')
  return { name, type: 'text/plain', size: new TextEncoder().encode(text).length, data: text }
}
