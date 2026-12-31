/** One part of an answer. AI programs write Markdown, and this is as much of it as an answer about a drawing needs. */
export type Block =
  | { kind: 'text'; text: string }
  | { kind: 'code'; text: string }
  | { kind: 'list'; numbered: boolean; start: number; items: string[] }
  | { kind: 'table'; head: string[]; rows: string[][] }

type Span = { text: string; style?: 'strong' | 'code' }

const ITEM = /^\s*(?:[-*•]|(\d{1,4})[.)])\s+(.*)$/
const FENCE = /^\s*```/
const RULE = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/

const cellsOf = (line: string) =>
  line.trim().replace(/^\||\|$/g, '').split(/(?<!\\)\|/).map((cell) => cell.replace(/\\\|/g, '|').trim())
const isTable = (lines: string[]) => lines.length > 1 && lines[0]!.includes('|') && lines[1]!.includes('-') && RULE.test(lines[1]!)

/** Cuts an answer at its empty lines. While it is being written only the last piece changes, so the others need no new work. */
export function pieces(answer: string): string[] {
  const all: string[] = []
  let open: string[] = []
  let inCode = false
  const close = () => {
    if (open.length > 0) all.push(open.join('\n'))
    open = []
  }
  for (const line of answer.split('\n')) {
    if (FENCE.test(line)) {
      if (!inCode) close()
      open.push(line)
      if (inCode) close()
      inCode = !inCode
    } else if (!inCode && line.trim() === '') close()
    else open.push(line)
  }
  close()
  return all
}

/** The blocks of one piece. */
export function blocksOf(piece: string): Block[] {
  const lines = piece.split('\n')
  if (FENCE.test(lines[0]!)) return [{ kind: 'code', text: lines.slice(1).filter((line) => !FENCE.test(line)).join('\n') }]
  const blocks: Block[] = []
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!
    if (isTable(lines.slice(i, i + 2))) {
      const end = lines.findIndex((next, at) => at > i + 1 && !next.includes('|'))
      const rows = lines.slice(i + 2, end < 0 ? undefined : end)
      blocks.push({ kind: 'table', head: cellsOf(line), rows: rows.map(cellsOf) })
      i += rows.length + 1
      continue
    }
    const item = ITEM.exec(line)
    const last = blocks.at(-1)
    if (item) {
      const numbered = item[1] !== undefined
      if (last?.kind === 'list' && last.numbered === numbered) last.items.push(item[2]!)
      else blocks.push({ kind: 'list', numbered, start: Number(item[1] ?? 1), items: [item[2]!] })
    } else if (last?.kind === 'list' && /^\s/.test(line)) last.items.push(`${last.items.pop()!} ${line.trim()}`)
    else {
      // A heading is only a line of its own here, because the panel is small.
      const text = line.replace(/^#{1,6}\s+(.*)$/, '**$1**')
      if (last?.kind === 'text') last.text += `\n${text}`
      else blocks.push({ kind: 'text', text })
    }
  }
  return blocks
}

/** Bold and code. Links stay the words they are: a drawing could make the AI write one that sends something away. */
export function spansOf(text: string): Span[] {
  return text.split(/(\*\*[^*\n]+\*\*|`[^`\n]+`)/).flatMap((part): Span[] => {
    if (!part) return []
    if (/^\*\*.+\*\*$/.test(part)) return [{ text: part.slice(2, -2), style: 'strong' }]
    return /^`.+`$/.test(part) ? [{ text: part.slice(1, -1), style: 'code' }] : [{ text: part }]
  })
}
