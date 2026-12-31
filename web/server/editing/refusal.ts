import { CliError } from '../cli/run.ts'

/**
 * The CLI explains in English why it will not change an object. These patterns read the fixed
 * sentences in `src/drawing/` of the CLI: transforms.rs, associative.rs, dependencies.rs, path.rs,
 * entities.rs, transaction.rs, derive.rs and derive/. The page has its own words for each code.
 */
const REASONS: [pattern: RegExp, code: string][] = [
  [/external references are unsupported/, 'EDIT_XREF'],
  [/draw order reference from 0x[0-9A-F]+ to 0x[0-9A-F]+ would be invalidated/, 'EDIT_NEEDS_ERASE'],
  [/protected reactor|associative HATCH|associative hatch/, 'EDIT_LINKED'],
  [/locked (or missing )?layer/, 'EDIT_LOCKED'],
  [/protected extension dictionary|expected a static XY INSERT|source XDATA|vertex identifiers or variable widths/, 'EDIT_PROTECTED'],
  [/set requires a change/, 'EDIT_SAME'],
  [/single-line attributes|constant attribute|attribute (tag|dictionary|reactor)/, 'EDIT_BLOCK_TEXT'],
  // CLI 12.0 only changes TEXT. The page sends no wrong characters, so the second one is about MTEXT too.
  [/value requires TEXT$|expected 1\.\.255 printable/, 'EDIT_OLD'],
  [/unsupported XY entity|value requires TEXT|dimension set accepts|placement requires LINE|expected XY LINE|expected LINE|degenerate curve segment/, 'EDIT_KIND'],
  [/trim needs an interior cut|misses target|AMBIGUOUS_SNAP/, 'EDIT_NO_CUT'],
  [/extension needs one reachable end|no extendable end/, 'EDIT_NO_EDGE'],
  [/break requires distinct interior/, 'EDIT_BREAK'],
  [/join requires|join needs|join exceeds|unsupported join|degenerate join/, 'EDIT_JOIN'],
  [/offset collapsed|offset changed closure|offset below|invalid radius/, 'EDIT_OFFSET'],
  [/lines on the same layer/, 'EDIT_LAYERS'],
  [/unique corner|corner pick|AMBIGUOUS_CORNER|invalid corner angle/, 'EDIT_NO_CORNER'],
  [/corner exceeds available line/, 'EDIT_CORNER_BIG'],
  [/coordinate precision|safe bounds|invalid (derived|generated)/, 'EDIT_TOO_FINE'],
  [/generated Model entities|geometry budget|array requires/, 'EDIT_TOO_MANY'],
]

/** Gives a refusal a code that the page can explain. Any other error stays as it is. */
export function explain(error: CliError): CliError {
  const code = REASONS.find(([pattern]) => pattern.test(error.message))?.[1]
  if (code) return new CliError(code, error.message)
  return error.code === 'LOSSY_WRITE_REFUSED' ? new CliError('EDIT_FILE', error.message) : error
}

/** The handles of the objects the CLI complained about. Empty when the whole file is the problem. */
export function blamed(message: string, handles: string[]): Set<string> {
  const byNumber = /operations\[(\d+)\]/.exec(message)
  if (byNumber) return new Set(handles.slice(Number(byNumber[1]), Number(byNumber[1]) + 1))
  const named = [
    ...message.matchAll(/reference from 0x[0-9A-F]+ to 0x([0-9A-F]+) would be invalidated/g),
    ...message.matchAll(/associative HATCH ([0-9A-F]+)/g),
    // The values of this object would be lost. With more reasons in the message, it is the file and not the object.
    ...message.matchAll(/^(?:LOSSY_WRITE_REFUSED: )?entity_\w+\(\d+: first=0x([0-9A-F]+)\)$/g),
  ].map((match) => match[1]!)
  const edges = /boundary handles \[([^\]]*)\]/.exec(message)?.[1]?.split(', ') ?? []
  const known = new Set([...named, ...edges])
  return new Set(handles.filter((handle) => known.has(handle.toUpperCase())))
}
