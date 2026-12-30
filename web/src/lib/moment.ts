/** The year in a `toDateString` text, which the standard writes as `Www Mmm dd yyyy` (with a sign before years past 9999 or before 0). */
const yearOf = (dateString: string) => dateString.slice(dateString.lastIndexOf(' ') + 1)

/**
 * A moment as the person says it: the time, with the date when it was not `today`, and the year when that was not this year.
 * `today` is in the form of `toDateString`; an empty or unknown `today` gives the whole date.
 * A moment that is no time at all (not finite, or outside the dates a `Date` can hold) gives `undefined`, so nothing is shown for it.
 */
export function momentText(at: number, today: string, language: string) {
  const moment = new Date(at)
  if (Number.isNaN(moment.getTime())) return undefined
  const dateString = moment.toDateString()
  const time = { hour: 'numeric', minute: '2-digit' } as const
  const isToday = dateString === today
  const isSameYear = today !== '' && yearOf(dateString) === yearOf(today)
  const day = isToday ? {} : { month: 'short', day: 'numeric', ...(!isSameYear && { year: 'numeric' }) } as const
  return {
    short: moment.toLocaleString(language, { ...day, ...time }),
    full: moment.toLocaleString(language, { dateStyle: 'full', timeStyle: 'medium' }),
    iso: moment.toISOString(),
  }
}

/** When a limit ends, as a weekday and a time. Nothing when it is not known, or is no moment at all. */
export function resetText(at: number | undefined, language: string) {
  if (!at) return undefined
  const moment = new Date(at)
  return Number.isNaN(moment.getTime()) ? undefined : moment.toLocaleString(language, { weekday: 'short', hour: 'numeric', minute: '2-digit' })
}
