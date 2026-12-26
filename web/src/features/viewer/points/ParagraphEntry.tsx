import { useLayoutEffect } from 'react'
import type { Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import { LINE_SPACING } from '../../../lib/textSpacing'
import type { Writing } from './TextEntry'
import { labelWidth } from './labelWidth'
import { FONT_PER_HEIGHT, fontSize, MIN_FONT } from './textSize'
import { useTyping } from './useTyping'

/** Types a text with several lines in its box, as AutoCAD's MTEXT does. A click beside it keeps the text, and Escape does not. */
export function ParagraphEntry({ at, height, width = 0, color, onFinish, onRefused, place }: Writing & { place: (p: Point) => Point }) {
  const { t } = useI18n()
  const { text, finish, boxRef, box } = useTyping<HTMLTextAreaElement>({ long: true, onFinish, onRefused })
  const { x, y } = place(at)
  const size = Math.max(MIN_FONT, fontSize(height, place))
  const pitch = (LINE_SPACING / FONT_PER_HEIGHT) * size
  // Without a width no line breaks, so the box grows with the longest one.
  const across = Math.max(size * 4, width > 0 ? place({ x: at.x + width, y: at.y }).x - x : Math.max(...text.split('\n').map((line) => labelWidth(line, size, size))))
  useLayoutEffect(() => boxRef.current?.focus(), [boxRef])
  // Measuring a long text is slow, so it is only done when the lines can break elsewhere.
  useLayoutEffect(() => {
    const { current } = boxRef
    if (!current) return
    current.style.height = '0'
    current.style.height = `${current.scrollHeight}px`
  }, [boxRef, text, size, across])
  return (
    <textarea
      {...box}
      aria-label={t.commandLine.text}
      rows={1}
      wrap={width > 0 ? 'soft' : 'off'}
      className="absolute top-0 left-0 origin-top-left cursor-text resize-none overflow-hidden bg-transparent p-0 caret-accent outline-none select-text"
      style={{
        color,
        fontSize: size,
        lineHeight: `${pitch}px`,
        width: across,
        // The capital letters of the first line start at the top of the box, and a line has its letters in the middle.
        transform: `translate(${x}px, ${y - (pitch - size / FONT_PER_HEIGHT) / 2}px)`,
      }}
      onKeyDown={(event) => {
        // Enter and Escape first belong to the Chinese input. Safari only tells so with the old key code.
        if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return
        if (event.key === 'Escape') finish('')
        if (event.key !== 'Enter' || !(event.ctrlKey || event.metaKey)) return
        event.preventDefault()
        finish(text)
      }}
    />
  )
}
