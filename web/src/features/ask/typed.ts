/** The list that the person asks for by writing: `/` for ready questions, `@` for layers and blocks. */
export type Typed = { list: 'questions' | 'names'; query: string; from: number }

/** What is being written just before the cursor. */
export function typedBefore(text: string, cursor: number): Typed | null {
  const before = text.slice(0, cursor)
  // Only at the start: a question may also have a slash in the middle, as in "1/2".
  const question = /^\/(\S*)$/.exec(before)
  if (question) return { list: 'questions', query: question[1]!, from: 0 }
  // Not in the middle of a Latin word, as in an address. Chinese has no spaces between words.
  const name = /(?<![\w.-])@([^\s@]*)$/.exec(before)
  return name && { list: 'names', query: name[1]!, from: name.index }
}

/** Those that begin with the query come first. */
export function matching<T extends { name: string }>(all: T[], query: string, most: number): T[] {
  const wanted = query.toLowerCase()
  const places = all.map((item) => ({ item, at: item.name.toLowerCase().indexOf(wanted) })).filter(({ at }) => at >= 0)
  return [...places.filter(({ at }) => at === 0), ...places.filter(({ at }) => at > 0)].slice(0, most).map(({ item }) => item)
}

/** Puts a ready question into what is written. What the person wrote themselves stays. */
export function withQuestion(text: string, typed: Typed | null, cursor: number, question: string): string {
  const [before, after] = typed ? [text.slice(0, typed.from), text.slice(cursor)] : [text, '']
  return [before, question, after].map((part) => part.trim()).filter(Boolean).join(' ')
}

/** The keyboard stays in the question, so the row that Enter picks is only named by its id. */
export const optionId = (list: string, index: number) => `${list}-${index}`
