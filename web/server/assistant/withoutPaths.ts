import { realpathSync } from 'node:fs'
import { CliError } from '../cli/run.ts'
import type { Tool } from './toolDoor.ts'

/** The AI has no use for where the files are, and on Windows that has the person's name in it. */
export function withoutPaths(tool: Tool, ...folders: string[]): Tool {
  // In JSON, and in JSON inside JSON, Windows paths have more backslashes.
  // The system may know a folder by a longer name than ours. A folder inside another one comes first.
  const forms = folders.flatMap((folder) => [realpathSync.native(folder), realpathSync(folder), folder]).flatMap((name) => {
    const once = JSON.stringify(name).slice(1, -1)
    return [JSON.stringify(once).slice(1, -1), once, name]
  })
  const hide = (text: string) => forms.reduce((left, form) => left.replaceAll(form, '.'), text)
  return {
    ...tool,
    run: (input, gone) => tool.run(input, gone).then(hide, (error: unknown) => {
      throw error instanceof CliError ? new CliError(error.code, hide(error.message)) : error
    }),
  }
}
