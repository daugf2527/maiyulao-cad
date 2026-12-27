import { CliError, runCli } from '../cli/run.ts'

type Edit = { snapshot_version: string; operations: object[] }

// Through 13.0.0, transaction.rs accepts only strict edits. These are the two complete
// top-level field lists from its Edit deserializer. No operation has run at this point.
const legacyErrors = new Set([
  'InvalidArgs: edit: unknown field `allow_lossy`, expected one of `snapshot_version`, `operations`, `dry_run`, `assertions`, `expected_changes`',
  'InvalidArgs: edit: unknown field `allow_lossy`, expected one of `snapshot_version`, `operations`, `dimension_styles`, `linetypes`, `max_operations`, `dry_run`, `assertions`, `expected_changes`',
])

/** Never let a partial edit silently detach a hatch or dimension. */
export async function runEdit(file: string, out: string, edit: Edit, signal: AbortSignal, run = runCli) {
  const write = (input: object) => run(['annotate', file, '--edit', '-', `--out=${out}`], { signal, input: JSON.stringify(input) })
  // EditExtendedReq in edit_lossy.rs defaults to lossy in #718. Check each time because
  // the CLI can be upgraded while the page stays open.
  const result = await write({ ...edit, allow_lossy: false }).catch((error: unknown) => {
    if (error instanceof CliError && error.code === 'INVALID_ARGS' && legacyErrors.has(error.message)) return write(edit)
    throw error
  })
  if (result.degraded === true) throw new CliError('LOSSY_WRITE_REFUSED', 'The edit would lose drawing data.')
  return result
}
