/** Calls `giveUp` when the program said nothing for this long, and the person had nothing to reply to in that time. */
export function quietClock(limit: number, askedUntil: () => number, giveUp: () => void) {
  let heard = Date.now()
  const check = () => {
    const left = Math.max(heard, askedUntil()) + limit - Date.now()
    if (left > 0) clock = setTimeout(check, left)
    else giveUp()
  }
  let clock = setTimeout(check, limit)
  return {
    heard: () => {
      heard = Date.now()
    },
    stop: () => clearTimeout(clock),
  }
}
