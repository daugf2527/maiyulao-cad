import { CliError } from '../cli/run.ts'

/**
 * The CLI explains in English why it will not change an object. These patterns read the fixed
 * sentences in `src/drawing/` of the CLI: transforms.rs, associative.rs, dependencies.rs,
 * entities.rs and transaction.rs. The page has its own words for each code.
 */
const REASONS: [pattern: RegExp, code: string][] = [
  [/external references are unsupported/, 'EDIT_XREF'],
  [/reference from 0x[0-9A-F]+ to 0x[0-9A-F]+ would be invalidated/, 'EDIT_ORDER'],
  [/protected reactor|associative HATCH|associative hatch/, 'EDIT_LINKED'],
  [/locked layer/, 'EDIT_LOCKED'],
  [/protected extension dictionary|expected a static XY INSERT/, 'EDIT_PROTECTED'],
  [/unsupported XY entity/, 'EDIT_KIND'],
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
  ].map((match) => match[1]!)
  const edges = /boundary handles \[([^\]]*)\]/.exec(message)?.[1]?.split(', ') ?? []
  const known = new Set([...named, ...edges])
  return new Set(handles.filter((handle) => known.has(handle.toUpperCase())))
}
