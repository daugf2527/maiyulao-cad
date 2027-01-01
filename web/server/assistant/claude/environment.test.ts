import assert from 'node:assert/strict'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import { cleanEnvironment, serviceHost } from './environment.ts'

const folder = mkdtempSync(path.join(tmpdir(), 'claude-settings-'))
after(() => rmSync(folder, { recursive: true }))

const SWITCHES = {
  CLAUDE_CODE_ENABLE_FINE_GRAINED_TOOL_STREAMING: '1', CLAUDE_CODE_DISABLE_ATTACHMENTS: '1', CLAUDE_CODE_DISABLE_ENVIRONMENT_INFO: '1', CLAUDE_CODE_DISABLE_AUTO_MEMORY: '1', CLAUDE_CODE_DISABLE_CLAUDE_MDS: '1',
}
/** Another service may not know how to send a tool's input piece by piece. */
const { CLAUDE_CODE_ENABLE_FINE_GRAINED_TOOL_STREAMING: _, ...ELSEWHERE } = SWITCHES
const clean = (source: Record<string, string>, settings = {}, platform: NodeJS.Platform = 'darwin') => cleanEnvironment(source, settings, platform)
const elsewhere = { ANTHROPIC_BASE_URL: 'https://ai.example.com/v1', ANTHROPIC_AUTH_TOKEN: 'token' }

test('a running Claude Code and a stray key do not come along', () => {
  const source = { PATH: '/bin', CLAUDECODE: '1', CLAUDE_CODE_SESSION_ID: 'x', ANTHROPIC_API_KEY: 'k', ANTHROPIC_AUTH_TOKEN: 't', CLAUDE_CONFIG_DIR: '/c', CLAUDE_CODE_OAUTH_TOKEN: 'mine' }
  assert.deepEqual(clean(source), { PATH: '/bin', CLAUDE_CONFIG_DIR: '/c', CLAUDE_CODE_OAUTH_TOKEN: 'mine', ...SWITCHES })
  assert.deepEqual(clean({ Anthropic_Api_Key: 'k', Path: 'C:' }, {}, 'win32'), { Path: 'C:', ...SWITCHES })
  assert.deepEqual(clean({ CLAUDE_CODE_DISABLE_ATTACHMENTS: '0' }), SWITCHES)
})

test('another service gets its own token, and never the sign-in of the person', () => {
  assert.deepEqual(clean({}, elsewhere), { ...elsewhere, ...ELSEWHERE })
  assert.deepEqual(clean(elsewhere), { ...elsewhere, ...ELSEWHERE })
  assert.deepEqual(clean({ ANTHROPIC_BASE_URL: elsewhere.ANTHROPIC_BASE_URL }), SWITCHES)
  // The token in the shell belongs to the address in the shell.
  assert.deepEqual(clean(elsewhere, { ANTHROPIC_BASE_URL: 'https://other.example.com' }), SWITCHES)
})

test('says where the words go when it is not Anthropic', () => {
  assert.equal(serviceHost(clean({}, elsewhere)), 'ai.example.com')
  assert.equal(serviceHost(clean({ ANTHROPIC_BASE_URL: 'https://api.anthropic.com' })), undefined)
  assert.equal(serviceHost(clean({})), undefined)
  assert.equal(serviceHost(clean({ CLAUDE_CODE_USE_BEDROCK: '1' })), 'Amazon Bedrock')
  assert.equal(serviceHost(clean({ CLAUDE_CODE_USE_VERTEX: 'true' }, elsewhere)), 'Google Vertex AI')
  assert.equal(serviceHost(clean({ CLAUDE_CODE_USE_FOUNDRY: '1' })), 'Microsoft Foundry')
  assert.equal(serviceHost(clean({ CLAUDE_CODE_USE_BEDROCK: '0' })), undefined)
})

test('a cloud behind another address is another service', () => {
  const address = 'https://me:secret@gateway.example.com:8443/v1?key=secret'
  const clouds = { BEDROCK: 'Amazon Bedrock', VERTEX: 'Google Vertex AI', FOUNDRY: 'Microsoft Foundry' }
  for (const [cloud, name] of Object.entries(clouds)) {
    const [on, itsAddress] = [{ [`CLAUDE_CODE_USE_${cloud}`]: '1' }, `ANTHROPIC_${cloud}_BASE_URL`]
    // It can come from the shell and from the settings.
    for (const environment of [clean({ ...on, [itsAddress]: address }), clean(on, { [itsAddress]: address })]) {
      assert.equal(serviceHost(environment), `${name} (gateway.example.com:8443)`)
    }
    for (const none of ['', ' ', 'gateway.example.com']) assert.equal(serviceHost(clean({ ...on, [itsAddress]: none })), name)
  }
  // The address of a cloud that is not in use leads nowhere.
  assert.equal(serviceHost(clean({ CLAUDE_CODE_USE_BEDROCK: '1', ANTHROPIC_VERTEX_BASE_URL: address })), 'Amazon Bedrock')
  assert.equal(serviceHost(clean({ ANTHROPIC_BEDROCK_BASE_URL: address })), undefined)
})

test('names the cloud that Claude Code picks when more than one is on', () => {
  const [bedrock, vertex, foundry] = ['BEDROCK', 'VERTEX', 'FOUNDRY'].map((cloud) => ({ [`CLAUDE_CODE_USE_${cloud}`]: '1' }))
  assert.equal(serviceHost(clean({ ...foundry, ...vertex, ...bedrock })), 'Amazon Bedrock')
  assert.equal(serviceHost(clean({ ...vertex, ...foundry })), 'Microsoft Foundry')
})

test('a cloud that is chosen in the settings comes along with what it needs', () => {
  const settings = { CLAUDE_CODE_USE_BEDROCK: '1', AWS_REGION: 'eu-west-1', ANTHROPIC_BEDROCK_BASE_URL: 'https://b.example.com', EDITOR: 'vi' }
  writeFileSync(path.join(folder, 'settings.json'), JSON.stringify({ env: settings }))
  const environment = cleanEnvironment({ CLAUDE_CONFIG_DIR: folder })
  assert.equal(serviceHost(environment), 'Amazon Bedrock (b.example.com)')
  assert.deepEqual([environment.AWS_REGION, environment.ANTHROPIC_BEDROCK_BASE_URL, environment.EDITOR], ['eu-west-1', 'https://b.example.com', undefined])
})

test('the way to the tools does not go through a proxy', () => {
  const { NO_PROXY, no_proxy } = clean({ HTTPS_PROXY: 'http://proxy:8080', no_proxy: 'intern.example.com' })
  assert.deepEqual([NO_PROXY, no_proxy], ['intern.example.com,127.0.0.1', 'intern.example.com,127.0.0.1'])
  assert.equal(clean({}).NO_PROXY, undefined)
})
