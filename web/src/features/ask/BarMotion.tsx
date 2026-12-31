import { Component, type RefObject } from 'react'
import { fly, flyToo, grow, seenAt } from './flow'

type Props = {
  /** The bar that is there now. */
  bar: RefObject<HTMLElement | null>
  /** The last question in the chat. */
  question: RefObject<HTMLElement | null>
  place: 'dock' | 'panel'
  wide: boolean
  /** How many questions there are. A new one flies out of the bar. */
  asked: number
  /** Where the bar was before this part of the page was loaded. */
  first?: DOMRect
}

/**
 * Lets the bar grow in its place, and fly between the drawing and the chat. It is a class, because only a class is told
 * just before the page changes, when the old bar can still be measured. Render it after the bars.
 */
export class BarMotion extends Component<Props> {
  componentDidMount() {
    const { bar, first } = this.props
    if (bar.current && first) grow(first, bar.current)
  }

  getSnapshotBeforeUpdate(before: Props): DOMRect | null {
    const { bar, place, wide } = this.props
    return bar.current && (before.place !== place || before.wide !== wide) ? seenAt(bar.current) : null
  }

  componentDidUpdate(before: Props, _state: unknown, from: DOMRect | null) {
    const { bar, question, place, asked } = this.props
    if (!from || !bar.current) return
    if (before.place === place) {
      grow(from, bar.current)
      return
    }
    fly(from, bar.current)
    if (place === 'panel' && asked > before.asked && question.current) {
      const { width, height } = question.current.getBoundingClientRect()
      flyToo(new DOMRect(from.left + 4, from.top + 4, width, height), question.current)
    }
  }

  render() {
    return null
  }
}
