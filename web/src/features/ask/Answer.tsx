import { memo } from 'react'
import { blocksOf, pieces, spansOf, type Block } from './markdown'

const Words = ({ text }: { text: string }) =>
  spansOf(text).map(({ text: words, style }, i) =>
    style === 'strong' ? <strong key={i} className="font-semibold text-ink">{words}</strong>
    : style === 'code' ? <code key={i} className="rounded bg-track px-1 py-px font-mono text-xs">{words}</code>
    : words,
  )

function Part({ block }: { block: Block }) {
  if (block.kind === 'code') return <pre className="overflow-x-auto rounded-md bg-track p-2 font-mono text-xs">{block.text}</pre>
  if (block.kind === 'text') return <p className="whitespace-pre-wrap"><Words text={block.text} /></p>
  if (block.kind === 'list') {
    const List = block.numbered ? 'ol' : 'ul'
    return (
      <List start={block.numbered ? block.start : undefined} className={`flex flex-col gap-0.5 pl-5 ${block.numbered ? 'list-decimal' : 'list-disc'}`}>
        {block.items.map((item, i) => <li key={i}><Words text={item} /></li>)}
      </List>
    )
  }
  return (
    <div className="card overflow-x-auto">
      <table className="w-full text-xs tabular-nums">
        <thead>
          <tr>{block.head.map((cell, i) => <th key={i} className="border-b border-line px-2 py-1 text-left font-medium text-muted"><Words text={cell} /></th>)}</tr>
        </thead>
        <tbody>
          {block.rows.map((row, i) => (
            <tr key={i} className="border-line not-last:border-b">
              {row.map((cell, j) => <td key={j} className="px-2 py-1 align-top"><Words text={cell} /></td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

const Piece = memo(({ text }: { text: string }) => blocksOf(text).map((block, i) => <Part key={i} block={block} />))

/** The words of the AI. They are only ever shown as text, never as HTML, links or pictures. */
export const Answer = memo(({ text }: { text: string }) => (
  <div className="flex flex-col gap-2 break-words">{pieces(text).map((piece, i) => <Piece key={i} text={piece} />)}</div>
))
