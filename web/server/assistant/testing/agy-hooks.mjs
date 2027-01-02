// Runs the hooks of a `--gemini-dir` as `agy` 1.5.25 does: `sh -c` in the folder of `hooks.json`, the call on stdin.
import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import path from 'node:path'

function commands(geminiDir, event) {
  if (!geminiDir || process.env.STAND_IN_AGY_NO_HOOKS === '1') return []
  let hooks
  try {
    hooks = JSON.parse(readFileSync(path.join(geminiDir, 'config', 'hooks.json'), 'utf8'))
  } catch {
    return []
  }
  return Object.values(hooks).flatMap((one) => (one[event] ?? []).flatMap((entry) => entry.hooks ?? [entry]))
}

const run = (geminiDir, command, input) => {
  const done = spawnSync(command, { shell: true, cwd: path.join(geminiDir, 'config'), input: JSON.stringify(input), encoding: 'utf8', timeout: 10_000 })
  try {
    return JSON.parse(done.stdout)
  } catch {
    // A hook that fails does not stop anything.
    return {}
  }
}

export function beforeModel(geminiDir, conversationId, lastUserInput) {
  for (const { command } of commands(geminiDir, 'PreInvocation')) {
    const said = run(geminiDir, command, { hookEventName: 'PreInvocation', conversationId, lastUserInput })
    if (said.terminationBehavior) return said.terminationBehavior
  }
  return undefined
}

/** The reason when a hook refused the call. */
export function beforeTool(geminiDir, toolCall) {
  for (const { command } of commands(geminiDir, 'PreToolUse')) {
    const said = run(geminiDir, command, { hookEventName: 'PreToolUse', toolCall })
    if (said.decision === 'deny') return said.reason
  }
  return undefined
}
