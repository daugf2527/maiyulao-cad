import { mkdir, rm, writeFile } from 'node:fs/promises'
import path from 'node:path'
import type { AiTool } from '../../../shared/chat.ts'

/** The name of our tool server, and of our agent. */
export const AGY_MCP_SERVER = 'cad'
export const AGY_AGENT = 'maiyulao-cad'
/** The one tool of `agy` that reaches a tool server. It is all that our agent needs. */
export const MCP_TOOL = 'call_mcp_tool'
/** A copy of an earlier session has each tool of the server by itself, under this name. */
export const eagerName = (tool: string) => `mcp_${AGY_MCP_SERVER}_${tool}`

const DENIED_PERMISSIONS = ['command(*)', 'unsandboxed(*)', 'read_file(*)', 'write_file(*)', 'read_url(*)', 'execute_url(*)', 'download_url(*)']

/**
 * The first layer: an agent of our own with `tools: []`. The model then gets none of the tools that act on this
 * computer or the web. When `agy` cannot read this file, it silently takes its full agent, so `seal.ts` checks.
 */
const AGENT = `---
name: ${AGY_AGENT}
description: Answers about one CAD drawing
mainAgent: true
subagent: false
excludeDefaultComponents: true
tools: []
mcpServers:
  - name: ${AGY_MCP_SERVER}
---

You help with one CAD drawing.
`

/**
 * The second layer, the hook. Before a tool it lets only our own tools run. Before the model it lets through only the
 * session that the question is in. That ends the check of `seal.ts`, which leaves a file behind, and every turn that
 * `agy` starts by itself: after an answer that was stopped, it goes on with it at its next start.
 */
function guardScript(allowedTools: readonly AiTool[], word: string): string {
  return `import { readFileSync, writeFileSync } from 'node:fs'
const ALLOWED = new Set(${JSON.stringify(allowedTools)})
const EAGER = new Set(${JSON.stringify(allowedTools.map(eagerName))})
const out = (answer) => process.stdout.write(JSON.stringify(answer) + '\\n')
let input = {}
try {
  input = JSON.parse(readFileSync(0, 'utf8'))
} catch {
  // Nothing is allowed then.
}
if (process.argv[2] === 'model') {
  const isCheck = input.lastUserInput === ${JSON.stringify(word)}
  if (isCheck) writeFileSync('checked', '')
  let open = ''
  try {
    open = readFileSync('open', 'utf8')
  } catch {
    // No question is on its way yet.
  }
  out(!isCheck && open !== '' && input.conversationId === open ? {} : { terminationBehavior: 'terminate' })
} else {
  const { name, args } = input.toolCall ?? {}
  const isOurs = EAGER.has(name) || (name === ${JSON.stringify(MCP_TOOL)} && args?.ServerName === ${JSON.stringify(AGY_MCP_SERVER)} && ALLOWED.has(args.ToolName))
  out(isOurs ? { decision: 'allow' } : { decision: 'deny', reason: 'Only the tools for the drawing work in this chat.' })
}
`
}

/** `agy` runs the command with `sh`, or with `cmd` on Windows. */
const quoted = (file: string) => (process.platform === 'win32' ? `"${file}"` : `'${file.replaceAll("'", "'\\''")}'`)

function hooks(node: string) {
  const run = (event: string) => ({ type: 'command', command: `${quoted(node)} ./guard.mjs ${event}`, timeout: 10 })
  return { 'maiyulao-cad-seal': { enabled: true, PreToolUse: [{ matcher: '*', hooks: [run('tool')] }], PreInvocation: [run('model')] } }
}

/** Where things are in a `--gemini-dir` of ours. */
export const sandboxFiles = (geminiDir: string) => ({
  settings: path.join(geminiDir, 'antigravity-cli', 'settings.json'),
  agent: path.join(geminiDir, 'config', 'agents', AGY_AGENT, 'agent.md'),
  hooks: path.join(geminiDir, 'config', 'hooks.json'),
  guard: path.join(geminiDir, 'config', 'guard.mjs'),
  servers: path.join(geminiDir, 'config', 'mcp_config.json'),
  checked: path.join(geminiDir, 'config', 'checked'),
  /** The id of the session whose question goes to the model. */
  open: path.join(geminiDir, 'config', 'open'),
  log: path.join(geminiDir, 'agy.log'),
})

/** In seconds. `ask_person` and "draw more" wait for a person, as long as they need. */
const REPLY_S = 24 * 60 * 60

/**
 * Our tool server, with the key for this one answer. The session names it too, but `agy` takes its time limit only from
 * this file, and would end a tool after three minutes without it.
 */
export const writeServer = (geminiDir: string, { url, key }: { url: string; key: string }) =>
  writeFile(
    sandboxFiles(geminiDir).servers,
    JSON.stringify({ mcpServers: { [AGY_MCP_SERVER]: { serverUrl: url, headers: { Authorization: `Bearer ${key}` }, timeoutSeconds: REPLY_S } } }),
    { mode: 0o600 },
  )

/**
 * Makes the working folder a repository of its own. Inside a repository, `agy` reads hooks, tool servers and agents from
 * every folder up to its root. A `.git` above a shared temporary folder could so run commands, or put another agent in
 * the place of ours. `agy` only takes a `.git` with all three of these for a repository.
 */
export async function ownRepository(folder: string) {
  const git = path.join(folder, '.git')
  await Promise.all(['objects', 'refs'].map((name) => mkdir(path.join(git, name), { recursive: true })))
  await writeFile(path.join(git, 'HEAD'), 'ref: refs/heads/main\n')
}

/**
 * Writes an own `--gemini-dir` with strict settings, our agent and the hook. Never reads or changes `~/.gemini`.
 * `word` is what the check before the first question says.
 */
export async function prepareAgySandbox(geminiDir: string, allowedTools: readonly AiTool[], word = '', node = process.execPath) {
  const files = sandboxFiles(geminiDir)
  await Promise.all([files.settings, files.agent].map((file) => mkdir(path.dirname(file), { recursive: true })))
  // What an earlier answer left must not count for this one.
  await Promise.all([files.checked, files.open, files.log].map((file) => rm(file, { force: true })))
  const settings = {
    agentMode: '',
    toolPermission: 'strict',
    allowNonWorkspaceAccess: false,
    disableSlashCommands: true,
    permissions: { allow: [`mcp(${AGY_MCP_SERVER}/*)`], deny: DENIED_PERMISSIONS },
  }
  const mine = { mode: 0o600 }
  await Promise.all([
    writeFile(files.settings, JSON.stringify(settings, null, 2), mine),
    writeFile(files.agent, AGENT, mine),
    writeFile(files.guard, guardScript(allowedTools, word), mine),
    writeFile(files.hooks, JSON.stringify(hooks(node), null, 2), mine),
  ])
}
