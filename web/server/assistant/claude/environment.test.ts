import assert from 'node:assert/strict'
import { test } from 'node:test'
import { cleanEnvironment, serviceHost } from './environment.ts'

const SWITCHES = {
  CLAUDE_CODE_DISABLE_ATTACHMENTS: '1', CLAUDE_CODE_DISABLE_ENVIRONMENT_INFO: '1', CLAUDE_CODE_DISABLE_AUTO_MEMORY: '1', CLAUDE_CODE_DISABLE_CLAUDE_MDS: '1',
}
const clean = (source: Record<string, string>, settings = {}, platform: NodeJS.Platform = 'darwin') => cleanEnvironment(source, settings, platform)
const elsewhere = { ANTHROPIC_BASE_URL: 'https://ai.example.com/v1', ANTHROPIC_AUTH_TOKEN: 'token' }

test('a running Claude Code and a stray key do not come along', () => {
  const source = { PATH: '/bin', CLAUDECODE: '1', CLAUDE_CODE_SESSION_ID: 'x', ANTHROPIC_API_KEY: 'k', ANTHROPIC_AUTH_TOKEN: 't', CLAUDE_CONFIG_DIR: '/c', CLAUDE_CODE_OAUTH_TOKEN: 'mine' }
  assert.deepEqual(clean(source), { PATH: '/bin', CLAUDE_CONFIG_DIR: '/c', CLAUDE_CODE_OAUTH_TOKEN: 'mine', ...SWITCHES })
  assert.deepEqual(clean({ Anthropic_Api_Key: 'k', Path: 'C:' }, {}, 'win32'), { Path: 'C:', ...SWITCHES })
  assert.deepEqual(clean({ CLAUDE_CODE_DISABLE_ATTACHMENTS: '0' }), SWITCHES)
})

test('another service gets its own token, and never the sign-in of the person', () => {
  assert.deepEqual(clean({}, elsewhere), { ...elsewhere, ...SWITCHES })
  assert.deepEqual(clean(elsewhere), { ...elsewhere, ...SWITCHES })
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
