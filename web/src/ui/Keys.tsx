/** How to do something from the keyboard: a command name to type, or keys to press together. */
export type KeysProps = { typed?: string; keys?: string[] }

export const Keys = ({ typed, keys = [] }: KeysProps) => (
  <>
    {typed && <code className="font-mono text-[11px] font-medium text-accent-ink">{typed}</code>}
    {keys.map((key) => (
      <kbd key={key} className="grid h-5 min-w-5 place-items-center rounded-[5px] border border-line bg-track px-1.5 font-sans text-[11px] font-medium text-ink">
        {key}
      </kbd>
    ))}
  </>
)
