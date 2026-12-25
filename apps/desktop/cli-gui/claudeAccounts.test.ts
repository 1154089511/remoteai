import { afterEach, expect, it, vi } from 'vitest';
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import type { PaseoAgent, PaseoAgentHandle, PaseoClient } from '@getpaseo/client';
import { claudeAccountEnvironment, selectedClaudeAccount } from './claudeAccounts';
import { CliService } from './service';
import { sideQuestion } from './sideQuestion';

const directories: string[] = [];
afterEach(async () => {
  vi.unstubAllEnvs();
  await Promise.all(directories.splice(0).map(path => rm(path, { recursive: true, force: true })));
});

async function fixture() {
  const root = await mkdtemp(join(tmpdir(), 'remoteai-claude-test-')); directories.push(root);
  const id = `claude_${'a'.repeat(32)}`;
  const directory = join(root, 'claude-profiles', id);
  await mkdir(join(root, 'accounts', id), { recursive: true });
  await writeFile(join(root, 'claude-selection.json'), JSON.stringify({ id }));
  await writeFile(join(root, 'accounts', id, 'claude-profile.json'), JSON.stringify({ id, configDir: directory,
    oauth: { encrypted: 'mock-ciphertext-not-a-token' } }));
  return { root, id, directory, runtimeRoot: join(root, 'cli-gui') };
}

async function questionFixture() {
  const { root, id, directory, runtimeRoot } = await fixture();
  const pkg = join(runtimeRoot, 'runtime/node_modules/@anthropic-ai/claude-code');
  await mkdir(pkg, { recursive: true });
  await writeFile(join(pkg, 'package.json'), JSON.stringify({ bin: { claude: 'cli.cjs' } }));
  await writeFile(join(pkg, 'cli.cjs'), `
    const input = require('node:fs').readFileSync(0, 'utf8');
    if (input === 'error') { console.error('Sensitive CLI diagnostics'); process.exit(1); }
    const result = JSON.stringify({
      args: process.argv.slice(2), input, directory: process.env.CLAUDE_CONFIG_DIR, cwd: process.cwd(),
      auth: process.env.ANTHROPIC_AUTH_TOKEN, proxy: process.env.REMOTEAI_GUI_PROXY_TOKEN,
      url: process.env.REMOTEAI_GUI_PROXY_URL, history: process.env.CLAUDE_CODE_SKIP_PROMPT_HISTORY,
    });
    console.log(JSON.stringify({ result }));
  `);
  await writeFile(join(root, 'claude-selection.json'), '{"id":null}');
  const runtime = { root: runtimeRoot, accountBridge: vi.fn(async () => { throw new Error('Wrong account'); }) };
  const sessionId = 'b9c58163-0ac1-484f-9431-fb8f0e821610';
  const snapshot = { provider: 'claude', cwd: root, model: 'sonnet', labels: {
    remoteaiClaudeAccount: id, remoteaiLocalCwd: undefined as string | undefined },
    persistence: { sessionId } };
  const refetch = vi.fn();
  const agent = { current: () => snapshot, timeline: { refetch } } as unknown as PaseoAgentHandle;
  const ask = (text: string) => sideQuestion(runtime, agent, text, new AbortController().signal);
  return { ask, snapshot, refetch, sessionId, directory };
}

it('forks the original login and session without persisting a prompt or inheriting proxy credentials', async () => {
  const { ask, refetch, sessionId, directory } = await questionFixture();
  vi.stubEnv('REMOTEAI_GUI_PROXY_TOKEN', 'private');
  vi.stubEnv('REMOTEAI_GUI_PROXY_URL', 'http://127.0.0.1');
  vi.stubEnv('ANTHROPIC_AUTH_TOKEN', 'private');
  const input = 'what changed? & $HOME';
  const result = JSON.parse(await ask(input));
  expect(result).toMatchObject({ directory, history: '1', input });
  expect(result.auth).toBeFalsy();
  expect(result).not.toHaveProperty('proxy');
  expect(result).not.toHaveProperty('url');
  expect(result.args).not.toContain(input);
  expect(result.args).toEqual(expect.arrayContaining(['--no-session-persistence', '--safe-mode', '--tools', '',
    '--strict-mcp-config', '--disable-slash-commands', '--model', 'sonnet', '--resume', sessionId, '--fork-session']));
  expect(refetch).not.toHaveBeenCalled();
  await expect(ask('error')).rejects.toThrow(/^client\.cliGui\.requestFailed$/);
});

it('uses only bounded visible messages when the first turn has no native session ID yet', async () => {
  const { ask, snapshot, refetch } = await questionFixture();
  snapshot.persistence.sessionId = '';
  refetch.mockResolvedValue({ agent: snapshot, entries: [
    { item: { type: 'assistant_message', text: 'a'.repeat(40_000) } },
    { item: { type: 'user_message', text: 'Hi<codex_gui_conversation_context>private</codex_gui_conversation_context>' } },
    { item: { type: 'tool_call', text: 'private' } }, { item: { type: 'reasoning', text: 'private' } },
    { item: { type: 'assistant_message', text: 'Hello' } },
  ] });
  const result = JSON.parse(await ask('Explain'));
  expect(result.args).not.toContain('--resume');
  expect(JSON.parse(result.input)).toEqual({ question: 'Explain', referenceMessages: [
    { role: 'assistant', text: 'a'.repeat(31_993) }, { role: 'user', text: 'Hi' }, { role: 'assistant', text: 'Hello' },
  ] });
});

it('uses the local project and projected transcript for side questions on a remote Claude session', async () => {
  const { ask, snapshot, refetch, sessionId } = await questionFixture();
  const remoteCwd = '/home/ubuntu/.remoteai/cli-gui/workspaces/remote-project';
  snapshot.cwd = remoteCwd;
  snapshot.labels.remoteaiLocalCwd = snapshot.cwd === remoteCwd ? process.cwd() : undefined;
  refetch.mockResolvedValue({ agent: snapshot, entries: [
    { item: { type: 'user_message', text: 'Review the patch.' } },
    { item: { type: 'assistant_message', text: 'I am checking the remote workspace.' } },
  ] });

  const result = JSON.parse(await ask('What is the next risk?'));
  expect(result.cwd).toBe(process.cwd());
  expect(result.args).not.toContain('--resume');
  expect(result.args).not.toContain(sessionId);
  expect(JSON.parse(result.input)).toEqual({ question: 'What is the next risk?', referenceMessages: [
    { role: 'user', text: 'Review the patch.' },
    { role: 'assistant', text: 'I am checking the remote workspace.' },
  ] });
  expect(refetch).toHaveBeenCalledOnce();
});

it('reads only the selected isolated profile and clears inherited proxy authentication', async () => {
  const data = await fixture();
  const binding = await selectedClaudeAccount(data.runtimeRoot);
  expect(binding).toEqual({ id: data.id, directory: data.directory });
  const env = claudeAccountEnvironment(binding!);
  expect(env.CLAUDE_CONFIG_DIR).toBe(data.directory);
  expect(env.ANTHROPIC_BASE_URL).toBe('https://api.anthropic.com');
  expect(env.ANTHROPIC_AUTH_TOKEN).toBe('');
  expect(env.ANTHROPIC_API_KEY).toBe('');
  expect(JSON.stringify(env)).not.toContain('mock-ciphertext');
  await writeFile(join(data.root, 'claude-selection.json'), '{"id":"../outside"}');
  await expect(selectedClaudeAccount(data.runtimeRoot)).rejects.toThrow('invalidRequest');
});

it('keeps an existing native session on its original account and model after selection changes', async () => {
  const data = await fixture();
  const snapshot = { id: 'native-1', provider: 'claude', model: 'sonnet', labels: {
    remoteai: 'cli-gui', remoteaiClaudeAccount: data.id }, cwd: data.root,
    status: 'idle', updatedAt: '2026-11-11T00:00:00Z', pendingPermissions: [] } as unknown as PaseoAgent;
  const subscription = Object.assign(vi.fn(), { ready: Promise.resolve() });
  const agent = { id: snapshot.id, current: () => snapshot, refresh: async () => ({ agent: snapshot }),
    status: 'idle', pendingPermissions: [], send: vi.fn(), timeline: { subscribe: () => subscription } };
  const client = { agents: { ref: () => agent as unknown as PaseoAgentHandle } } as unknown as PaseoClient;
  const accountBridge = vi.fn(async () => { throw new Error('Native sessions cannot use the proxy bridge'); });
  const service = new CliService({ root: data.runtimeRoot, connect: async () => client,
    status: async () => ({ status: 'ready', version: 'fixture' }), install() {}, close: async () => {}, accountBridge }, vi.fn());
  await writeFile(join(data.root, 'claude-selection.json'), '{"id":null}');
  const catalog = await service.request({ action: 'catalog', engine: 'claude', id: snapshot.id });
  expect(catalog).toMatchObject({ models: [{ id: 'sonnet' }] });
  expect(catalog).not.toHaveProperty('usesGuiModels');
  await service.request({ action: 'send', engine: 'claude', id: snapshot.id,
    text: 'mock prompt', messageId: 'message-1', model: 'sonnet' });
  expect(agent.send).toHaveBeenCalledWith('mock prompt', { messageId: 'message-1' });
  expect(accountBridge).not.toHaveBeenCalled();
  await expect(service.request({ action: 'send', engine: 'claude', id: snapshot.id,
    text: 'mock prompt', messageId: 'message-2', model: 'another-model' })).rejects.toThrow('invalidRequest');
});

it('creates a native Claude session with the selected isolated profile without a proxy bridge', async () => {
  const data = await fixture();
  const snapshot = { id: 'native-new', provider: 'claude', model: 'sonnet', labels: {
    remoteai: 'cli-gui', remoteaiClaudeAccount: data.id }, cwd: data.root,
    status: 'idle', updatedAt: '2026-11-11T00:00:00Z', pendingPermissions: [] } as unknown as PaseoAgent;
  const subscription = Object.assign(vi.fn(), { ready: Promise.resolve() });
  const agent = { id: snapshot.id, refresh: async () => ({ agent: snapshot }),
    timeline: { subscribe: () => subscription } } as unknown as PaseoAgentHandle;
  const create = vi.fn(async () => agent);
  const client = { agents: { create }, providers: { refresh: vi.fn(), waitForReady: async () => ({
    entries: [{ provider: 'claude', status: 'ready', models: [{ id: 'sonnet', label: 'Sonnet' }], modes: [] }],
  }) } } as unknown as PaseoClient;
  const accountBridge = vi.fn(async () => { throw new Error('Unexpected proxy bridge'); });
  const service = new CliService({ root: data.runtimeRoot, connect: async () => client,
    status: async () => ({ status: 'ready', version: 'fixture' }), install() {}, close: async () => {},
    accountBridge }, vi.fn());
  await service.request({ action: 'create', engine: 'claude', cwd: data.root, model: 'sonnet' });
  expect(create).toHaveBeenCalledWith(expect.objectContaining({
    labels: { remoteai: 'cli-gui', remoteaiClaudeAccount: data.id },
    config: { provider: 'claude/sonnet', modeId: undefined },
    env: expect.objectContaining({ CLAUDE_CONFIG_DIR: data.directory,
      ANTHROPIC_AUTH_TOKEN: '', ANTHROPIC_BASE_URL: 'https://api.anthropic.com' }),
  }));
  expect(accountBridge).not.toHaveBeenCalled();
});
