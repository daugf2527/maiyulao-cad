// Adapted from Kinemate, packages/ai/src/claude/environment.ts. Copyright 2026 Yi Xian and Kinemate contributors.
// Licensed under the Apache License, Version 2.0. See LICENSE-APACHE in this folder. Changed: only the person's own
// sign-in, and the switches at the end.
import { readFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'

type Names = Record<string, string>

/** What a running Claude Code leaves behind. The helper may itself be started from one. Every other `CLAUDE_CODE_` name counts too. */
const LEFTOVERS = new Set(['CLAUDECODE', 'CLAUDE_AGENT_SDK_VERSION', 'CLAUDE_PID', 'CLAUDE_EFFORT'])
/** People set these themselves. */
const KEPT = new Set([
  'CLAUDE_CODE_OAUTH_TOKEN', 'CLAUDE_CODE_USE_BEDROCK', 'CLAUDE_CODE_USE_VERTEX', 'CLAUDE_CODE_USE_FOUNDRY', 'CLAUDE_CODE_GIT_BASH_PATH',
])
/** Where Claude Code runs, its sign-in there, and its models. */
const SERVICE = /^(?:ANTHROPIC_BASE_URL|ANTHROPIC_AUTH_TOKEN|ANTHROPIC_MODEL|ANTHROPIC_DEFAULT_[A-Z0-9_]+_MODEL)$/

/** The clouds that people choose in the settings, and what each of them needs. */
const CLOUD = /^(?:CLAUDE_CODE_(?:USE_(?:BEDROCK|VERTEX|FOUNDRY)|SKIP_(?:BEDROCK|VERTEX|FOUNDRY)_AUTH)|AWS_[A-Z0-9_]+|ANTHROPIC_(?:BEDROCK|VERTEX|FOUNDRY)_[A-Z0-9_]+|CLOUD_ML_REGION|VERTEX_REGION_[A-Z0-9_]+|GOOGLE_[A-Z0-9_]+)$/

/**
 * Claude Code starts without the person's settings, so the service they chose there has to come this way. Nothing else
 * of the file is used, and nothing of it is ever logged.
 */
function serviceFromSettings(source: NodeJS.ProcessEnv = process.env, home = os.homedir()): Names {
  const folder = source.CLAUDE_CONFIG_DIR?.trim() || path.join(home, '.claude')
  try {
    // Some editors on Windows put an invisible mark at the start.
    const settings: unknown = JSON.parse(readFileSync(path.join(folder, 'settings.json'), 'utf8').replace(/^\uFEFF/, ''))
    const env = (settings as { env?: unknown } | null)?.env
    if (env === null || typeof env !== 'object') return {}
    return Object.fromEntries(
      Object.entries(env).filter((entry): entry is [string, string] => (SERVICE.test(entry[0]) || CLOUD.test(entry[0])) && typeof entry[1] === 'string' && entry[1].trim() !== ''),
    )
  } catch {
    return {}
  }
}

function leadsElsewhere(address: string | undefined): boolean {
  if (!address?.trim()) return false
  return !URL.canParse(address) || new URL(address).origin !== 'https://api.anthropic.com'
}

/** The settings win over the shell. An address goes only with its token: without one, Claude Code sends the person's own sign-in there. */
function chooseService(shell: Names, settings: Names): Names {
  const [shellAddress, address] = [shell, settings].map((names) => names.ANTHROPIC_BASE_URL?.trim())
  // What the shell names beside another address, such as its token, is for that one only.
  const service = address && shellAddress && address !== shellAddress ? { ...settings } : { ...shell, ...settings }
  if (leadsElsewhere(service.ANTHROPIC_BASE_URL)) {
    if (service.ANTHROPIC_AUTH_TOKEN?.trim()) return service
    return { ...(!shellAddress && shell), ...(!address && settings) }
  }
  // A token that is only in the shell would cost money by surprise.
  if (!settings.ANTHROPIC_AUTH_TOKEN) delete service.ANTHROPIC_AUTH_TOKEN
  return service
}

/** Everything Claude Code gets from its surroundings. A stray API key would cost money by surprise, so it stays out. */
export function cleanEnvironment(
  source: NodeJS.ProcessEnv = process.env,
  settings: Names = serviceFromSettings(source),
  platform: NodeJS.Platform = process.platform,
): Names {
  const clean: Names = {}
  const shell: Names = {}
  for (const [name, value] of Object.entries(source)) {
    // On Windows, big and small letters are the same.
    const same = platform === 'win32' ? name.toUpperCase() : name
    if (value === undefined || same === 'ANTHROPIC_API_KEY' || LEFTOVERS.has(same)) continue
    if (same.startsWith('CLAUDE_CODE_') && !KEPT.has(same)) continue
    if (SERVICE.test(same) || same === 'ANTHROPIC_CUSTOM_HEADERS') shell[same] = value
    else clean[name] = value
  }
  // Our tools are on this computer, so no proxy may see the way to them.
  const direct = [source.NO_PROXY ?? source.no_proxy, '127.0.0.1'].filter(Boolean).join(',')
  const chosen = chooseService(shell, settings)
  return {
    ...clean,
    ...(Object.keys(clean).some((name) => /^(?:https?|all)_proxy$/i.test(name)) && { NO_PROXY: direct, no_proxy: direct }),
    ...chosen,
    // The steps of a drawing then arrive one by one, and not all at the end. Other services may not know this.
    ...(!serviceHost({ ...clean, ...chosen }) && { CLAUDE_CODE_ENABLE_FINE_GRAINED_TOOL_STREAMING: '1' }),
    // Without this, "@/any/file" in a question puts that file into the chat, also when every tool is off.
    CLAUDE_CODE_DISABLE_ATTACHMENTS: '1',
    // The AI needs no folder, system or account name of the person.
    CLAUDE_CODE_DISABLE_ENVIRONMENT_INFO: '1',
    // No notes about the person or the drawing for later chats, and none from earlier ones.
    CLAUDE_CODE_DISABLE_AUTO_MEMORY: '1',
    CLAUDE_CODE_DISABLE_CLAUDE_MDS: '1',
  }
}

/** In the order in which Claude Code picks one when more than one is on, each with the name of the address that leads its questions elsewhere. */
const CLOUDS = [
  { use: 'CLAUDE_CODE_USE_BEDROCK', name: 'Amazon Bedrock', address: 'ANTHROPIC_BEDROCK_BASE_URL' },
  { use: 'CLAUDE_CODE_USE_FOUNDRY', name: 'Microsoft Foundry', address: 'ANTHROPIC_FOUNDRY_BASE_URL' },
  { use: 'CLAUDE_CODE_USE_VERTEX', name: 'Google Vertex AI', address: 'ANTHROPIC_VERTEX_BASE_URL' },
]
const isOn = (value = '') => /^(?:1|true|yes|on)$/i.test(value.trim())

/** Without the path and a password that may be in it. Claude Code sends nothing to an address that is not valid. */
const hostOf = (address = '') => (URL.canParse(address) ? new URL(address).host : undefined)

/**
 * The name of the service when it is not Anthropic's own, so the page can say where names and texts go. The person agrees
 * to this name, so it has to change whenever they go to another place.
 */
export function serviceHost(environment: Names): string | undefined {
  const cloud = CLOUDS.find(({ use }) => isOn(environment[use]))
  if (cloud) {
    const host = hostOf(environment[cloud.address])
    return host ? `${cloud.name} (${host})` : cloud.name
  }
  const address = environment.ANTHROPIC_BASE_URL
  return leadsElsewhere(address) ? hostOf(address) : undefined
}
