import { realpathSync } from 'node:fs'
import { CliError } from '../cli/run.ts'
import type { Tool } from './toolDoor.ts'

/** The AI has no use for where the files are, and on Windows that has the person's name in it. */
export function withoutPaths(tool: Tool, folder: string): Tool {
  // In JSON, and in JSON inside JSON, Windows paths have more backslashes.
  const forms = [realpathSync(folder), folder].flatMap((name) => {
    const once = JSON.stringify(name).slice(1, -1)
    return [JSON.stringify(once).slice(1, -1), once, name]
  })
  const hide = (text: string) => forms.reduce((left, form) => left.replaceAll(form, '.'), text)
  return {
    ...tool,
    run: (input) => tool.run(input).then(hide, (error: unknown) => {
      throw error instanceof CliError ? new CliError(error.code, hide(error.message)) : error
    }),
  }
}
