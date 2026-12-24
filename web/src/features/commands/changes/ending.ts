import type { Messages } from '../../../i18n/en.ts'
import type { Edit } from '../../../lib/types.ts'

/** Why an answer does not work here. The page has words for each code. */
export type Problem = keyof Messages['errors'] & `EDIT_${string}`
export type Outcome = { edit: Edit } | { problem: Problem }

export const problem = (code: Problem): Outcome => ({ problem: code })
