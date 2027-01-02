import { useLayoutEffect } from 'react'
import type { Justify, Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import { FONT_PER_HEIGHT, fontSize, MIN_FONT, placeOf } from './textSize'
import type { Refusal } from './typed'
import { useTyping } from './useTyping'

export type Writing = {
  /** Where this line starts, in the drawing. */
  at: Point
  height: number
  rotation: number
  justify: Justify
  /** How wide a text with several lines is. One line has no width, and a width of 0 never breaks a line. */
  width?: number
  /** True while the lines before this one are not in the drawing yet. */
  earlier: boolean
  color: string
  /** Enter: the line is ready, and the next one starts below it. */
  onLine: (text: string) => void
  /** The last line, which may be empty. */
  /** Returns false when the text has to wait. */
  onFinish: (text: string) => boolean
  /** The text was too long, and the rest was left out. */
  onRefused: (why: Refusal) => void
}

/** Types text in its own place, size and angle, as AutoCAD's TEXT does. A real text box, so Chinese input works. */
export function TextEntry({ at, height, rotation, justify, earlier, color, onLine, onFinish, onRefused, place }: Writing & { place: (p: Point) => Point }) {
  const { t } = useI18n()
  const { text, setText, finish, boxRef, box } = useTyping<HTMLInputElement>({ earlier, onFinish, onRefused })
  useLayoutEffect(() => boxRef.current?.focus(), [boxRef])

  const { x, y } = place(at)
  const size = Math.max(MIN_FONT, fontSize(height, place))
  const { across, down } = placeOf(justify)
  return (
    <input
      {...box}
      aria-label={t.commandLine.text}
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
