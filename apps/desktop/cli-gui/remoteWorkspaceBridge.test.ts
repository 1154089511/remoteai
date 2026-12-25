import { createServer, type Server } from 'node:net';
import { afterEach, describe, expect, it } from 'vitest';
import { closeRemoteWorkspace, configureRemoteWorkspace, forwardRemoteWorkspace,
  remoteClaudeEnvironment, type RemoteWorkspaceContext } from './remoteWorkspaceBridge';

const context: RemoteWorkspaceContext = {
  address: '127.0.0.1:43120', bridgeToken: 'a'.repeat(64), workspaceToken: 'b'.repeat(64),
  profileId: 'ubuntu-vm', profileRevision: 2, remoteCwd: '/home/user/.remoteai/workspaces/project',
  remoteConfigDir: '/home/user/.remoteai/sessions/one/claude',
};

const servers: Server[] = [];

async function bridge(handler: (request: Record<string, unknown>) => Record<string, unknown>) {
  const server = createServer(socket => {
    let data = '';
    socket.on('data', chunk => {
      data += chunk.toString('utf8');
      const end = data.indexOf('\n');
      if (end < 0) return;
      const request = JSON.parse(data.slice(0, end)) as Record<string, unknown>;
      socket.end(`${JSON.stringify(handler(request))}\n`);
    });
  });
  servers.push(server);
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('bridge listener did not bind');
  return { ...context, address: `127.0.0.1:${address.port}` };
}

afterEach(async () => {
  await Promise.all(servers.splice(0).map(server => new Promise<void>(resolve => server.close(() => resolve()))));
});

describe('remote Claude environment', () => {
  it('rewrites only the loopback account bridge port and uses the isolated VM config directory', () => {
    const environment = remoteClaudeEnvironment({
      ANTHROPIC_BASE_URL: 'http://127.0.0.1:40000/route/claude',
      ANTHROPIC_AUTH_TOKEN: 'local-bridge-token',
      CLAUDE_CONFIG_DIR: 'C:/local/profile',
    }, context, 43121);
    expect(environment).toEqual({
      ANTHROPIC_BASE_URL: 'http://127.0.0.1:43121/route/claude',
      ANTHROPIC_AUTH_TOKEN: 'local-bridge-token',
      CLAUDE_CONFIG_DIR: context.remoteConfigDir,
    });
  });

  it('rejects an account endpoint outside local loopback', () => {
    expect(() => remoteClaudeEnvironment({ ANTHROPIC_BASE_URL: 'http://10.0.0.4:40000/api' }, context, 43121))
      .toThrow('client.cliGui.accountUnavailable');
  });

  it('rejects invalid forwarded ports and workspace contexts', () => {
    expect(() => remoteClaudeEnvironment({ ANTHROPIC_BASE_URL: 'http://127.0.0.1:40000/api' }, context, 0))
      .toThrow('client.cliGui.remoteWorkspaceUnavailable');
    expect(() => remoteClaudeEnvironment({ ANTHROPIC_BASE_URL: 'http://127.0.0.1:40000/api' },
      { ...context, bridgeToken: 'short' }, 43121)).toThrow('client.cliGui.remoteWorkspaceUnavailable');
  });

  it('authenticates bridge requests and returns the forwarded VM port', async () => {
    const workspace = await bridge(request => {
      expect(request).toMatchObject({ bridgeToken: context.bridgeToken, workspaceToken: context.workspaceToken,
        op: 'forward', localPort: 40000 });
      return { ok: true, remotePort: 43121 };
    });
    await expect(forwardRemoteWorkspace(workspace, 40000)).resolves.toBe(43121);
  });

  it('passes Claude environment configuration and close requests to the authenticated bridge', async () => {
    const requests: Record<string, unknown>[] = [];
    const workspace = await bridge(request => {
      requests.push(request);
      return { ok: true };
    });
    await configureRemoteWorkspace(workspace, { ANTHROPIC_AUTH_TOKEN: 'test-token' });
    await closeRemoteWorkspace(workspace);
    expect(requests.map(request => request.op)).toEqual(['configure', 'close']);
    expect(requests[0]).toMatchObject({ bridgeToken: context.bridgeToken, workspaceToken: context.workspaceToken,
      environment: { ANTHROPIC_AUTH_TOKEN: 'test-token' } });
  });

  it('preserves an explicit remote launch error from the bridge', async () => {
    const workspace = await bridge(() => ({ ok: false, error: 'client.cliGui.remoteClaudeUnavailable' }));
    await expect(closeRemoteWorkspace(workspace)).rejects.toThrow('client.cliGui.remoteClaudeUnavailable');
  });
});
