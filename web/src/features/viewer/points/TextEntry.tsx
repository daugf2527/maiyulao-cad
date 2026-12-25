import { useLayoutEffect, useRef, useState } from 'react'
import { MAX_TEXT, type Justify, type Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import { FONT_PER_HEIGHT, fontSize, placeOf } from './textSize'

export type Writing = {
  /** Where this line starts, in the drawing. */
  at: Point
  height: number
  rotation: number
  justify: Justify
  color: string
  /** Enter: the line is ready, and the next one starts below it. */
  onLine: (text: string) => void
  /** The last line, which may be empty. */
  onFinish: (text: string) => void
}

/** Smaller letters than this cannot be read while typing. */
const MIN_PIXELS = 11

/** Types text in its own place, size and angle, as AutoCAD's TEXT does. A real text box, so Chinese input works. */
export function TextEntry({ at, height, rotation, justify, color, onLine, onFinish, place }: Writing & { place: (p: Point) => Point }) {
  const { t } = useI18n()
  const [text, setText] = useState('')
  const boxRef = useRef<HTMLInputElement>(null)
  /** Taking the box away also takes the focus away, and that must not finish it a second time. */
  const done = useRef(false)
  useLayoutEffect(() => boxRef.current?.focus(), [])

  const finish = (last: string) => {
    if (done.current) return
    done.current = true
    onFinish(last)
  }
  const { x, y } = place(at)
  const size = Math.max(MIN_PIXELS, fontSize(height, place))
  const { across, down } = placeOf(justify)
  return (
    <input
      ref={boxRef}
      aria-label={t.commandLine.text}
      value={text}
      maxLength={MAX_TEXT}
      spellCheck={false}
      autoComplete="off"
      className="absolute top-0 left-0 origin-top-left cursor-text border-b border-dashed border-accent bg-transparent p-0 leading-none caret-accent outline-none select-text"
      style={{
        color,
        fontSize: size,
        height: size * 1.25,
        // As wide as the text, with room for the next letters.
        width: `${[...text].reduce((width, letter) => width + (letter > '\u2e7f' ? 1 : 0.62), 2)}em`,
        textAlign: across === 0 ? 'left' : across === 1 ? 'right' : 'center',
        // The letters stand on a line that is one font size below the top of the box.
        transform: `translate(${x}px, ${y}px) rotate(${-rotation}deg) translate(${-across * 100}%, ${(size * down) / FONT_PER_HEIGHT - size}px)`,
      }}
      // The CLI takes no tabs.
      onChange={(event) => setText(event.target.value.replaceAll('\t', ' '))}
      onPointerDown={(event) => event.stopPropagation()}
      onBlur={() => finish(text)}
      onKeyDown={(event) => {
        // Enter and Escape first belong to the Chinese input. Safari only tells so with the old key code.
        if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return
        if (event.key === 'Escape') finish('')
        if (event.key !== 'Enter') return
        event.preventDefault()
        if (text.trim() === '') finish('')
        else {
          setText('')
          onLine(text)
        }
      }}
    />
  )
}
