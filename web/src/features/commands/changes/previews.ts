import type { Shape } from '../../../../shared/types.ts'
import type { Edit } from '../../../lib/types.ts'
import { fits, preview, shownBy, type Answer, type Context, type Ending, type Question, type Script, type Settings } from './script.ts'

const NONE: Shape[] = []

/** What the drawing would look like with one more answer to a question, or how it is so far without one. */
export function previewsOf(script: Script, question: Question, answers: Answer[], context: Context, settings: Settings) {
  const ending = (given: Answer | null): Ending | null =>
    given && fits(question, given) ? preview(script, [...answers, given], context, settings) : shownBy(question)
  return {
    editBy: (given: Answer | null): Edit | null => {
      const result = ending(given)
      return result && 'edit' in result ? result.edit : null
    },
    drawnBy: (given: Answer | null): Shape[] => {
      const result = ending(given)
      return result && 'draw' in result ? result.draw : NONE
    },
  }
}
