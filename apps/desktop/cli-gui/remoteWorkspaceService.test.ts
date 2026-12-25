import { afterEach, expect, it, vi } from 'vitest';
import { createServer, type Server } from 'node:net';
import { mkdtemp, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import type { PaseoAgentHandle, PaseoClient } from '@getpaseo/client';
import type { CliRemoteWorkspace } from '../../../shared/cli-gui/types';
import type { AccountBridge } from './bridge';
import { CliService } from './service';

const directories: string[] = [];
const servers: Server[] = [];
afterEach(async () => {
  await Promise.all(servers.splice(0).map(server => new Promise<void>(resolve => server.close(() => resolve()))));
  await Promise.all(directories.splice(0).map(path => rm(path, { recursive: true, force: true })));
});

async function bridge() {
  const requests: Record<string, unknown>[] = [];
  const server = createServer(socket => {
    let data = '';
    socket.on('data', chunk => {
      data += chunk.toString('utf8');
      const end = data.indexOf('\n');
      if (end < 0) return;
      requests.push(JSON.parse(data.slice(0, end)) as Record<string, unknown>);
      socket.end(`${JSON.stringify({ ok: true, remotePort: 43121 })}\n`);
    });
  });
  servers.push(server);
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('bridge listener did not bind');
  return { requests, address: `127.0.0.1:${address.port}` };
}

it('keeps the local project cwd in the host daemon and sends VM paths only through the remote launcher', async () => {
  const root = await mkdtemp(join(tmpdir(), 'remoteai-workspace-service-'));
  directories.push(root);
  const listener = await bridge();
  const remoteWorkspace: CliRemoteWorkspace = {
    address: listener.address, bridgeToken: 'a'.repeat(64), workspaceToken: 'b'.repeat(64),
    profileId: 'ubuntu-vm', profileRevision: 3,
    remoteCwd: '/home/ubuntu/.remoteai/cli-gui/workspaces/remote-project',
    remoteConfigDir: '/home/ubuntu/.remoteai/cli-gui/sessions/remote-project/claude',
  };
  const remoteTarget = { profileId: 'ubuntu-vm', profileName: 'Ubuntu VM', profileRevision: 3 };
  const snapshot = { id: 'remote-agent', provider: 'claude', model: 'native-claude', cwd: root,
    labels: { remoteai: 'cli-gui', remoteaiRoute: 'route-1', remoteaiLocalCwd: root,
      remoteaiProfileId: 'ubuntu-vm', remoteaiProfileRevision: '3' },
    status: 'idle', updatedAt: new Date().toISOString(), pendingPermissions: [] };
  const unsubscribe = Object.assign(vi.fn(), { ready: Promise.resolve() });
  const agent = { id: snapshot.id, current: () => snapshot, refresh: async () => ({ agent: snapshot }),
    timeline: { subscribe: () => unsubscribe } } as unknown as PaseoAgentHandle;
  const create = vi.fn(async (_input: { cwd: string; env?: Record<string, string> }) => agent);
  const client = { agents: { create }, providers: { refresh: vi.fn(), waitForReady: async () => ({
    entries: [{ provider: 'claude', status: 'ready', models: [{ id: 'native-claude', isDefault: true }], modes: [] }],
  }) } } as unknown as PaseoClient;
  const accountBridge = {
    models: async () => [{ id: 'gui-model', label: 'GUI model' }],
    route: vi.fn(async () => 'route-1'),
    environment: () => ({ ANTHROPIC_BASE_URL: 'http://127.0.0.1:43120/route/claude',
      ANTHROPIC_AUTH_TOKEN: 'c'.repeat(64) }),
    selection: () => ({ model: 'gui-model' }),
  };
  const service = new CliService({ root: join(root, 'runtime'), connect: async () => client,
    status: async () => ({ status: 'ready', version: 'fixture' }), install() {}, close: async () => {},
    accountBridge: async () => accountBridge as unknown as AccountBridge }, vi.fn());

  try {
    await service.request({ action: 'create', engine: 'claude', cwd: root, model: 'gui-model',
      remoteTarget, remoteWorkspace });
    expect(create).toHaveBeenCalledWith(expect.objectContaining({ cwd: root,
      env: { REMOTEAI_REMOTE_WORKSPACE_CONTEXT: JSON.stringify(remoteWorkspace) },
      labels: expect.objectContaining({ remoteaiLocalCwd: root, remoteaiProfileId: 'ubuntu-vm' }),
    }));
    expect(create.mock.calls[0]?.[0]?.cwd).not.toBe(remoteWorkspace.remoteCwd);
    expect(listener.requests.map(request => request.op)).toEqual(['forward', 'configure']);
    expect(listener.requests[1].environment).toMatchObject({
      ANTHROPIC_BASE_URL: 'http://127.0.0.1:43121/route/claude', CLAUDE_CONFIG_DIR: remoteWorkspace.remoteConfigDir,
    });
  } finally {
    await service.close();
  }
  expect(listener.requests.map(request => request.op)).toEqual(['forward', 'configure', 'close']);
});
