import { createConnection, type Socket } from 'node:net';
import { spawn } from 'node:child_process';
import type { CliRemoteWorkspace } from '../../../shared/cli-gui/types';

export type RemoteWorkspaceContext = CliRemoteWorkspace;

const MAX_REPLY_BYTES = 16 * 1024;

function address(value: string) {
  const match = /^(127\.0\.0\.1):(\d{1,5})$/.exec(value);
  const port = Number(match?.[2]);
  if (!match || !Number.isInteger(port) || port < 1 || port > 65535) {
    throw new Error('client.cliGui.remoteWorkspaceUnavailable');
  }
  return { host: match[1], port };
}

function valid(context: RemoteWorkspaceContext) {
  return !!context && typeof context === 'object'
    && /^[a-f\d]{64}$/i.test(context.bridgeToken)
    && /^[a-f\d]{64}$/i.test(context.workspaceToken)
    && /^[\w-]{1,128}$/.test(context.profileId)
    && Number.isSafeInteger(context.profileRevision) && context.profileRevision > 0
    && typeof context.remoteCwd === 'string' && context.remoteCwd.startsWith('/')
    && !context.remoteCwd.includes('\0') && typeof context.remoteConfigDir === 'string'
    && context.remoteConfigDir.startsWith('/') && !context.remoteConfigDir.includes('\0');
}

function line(socket: Socket): Promise<string> {
  return new Promise((resolve, reject) => {
    let data = Buffer.alloc(0);
    const cleanup = () => {
      socket.off('readable', read);
      socket.off('error', failed);
      socket.off('close', closed);
    };
    const read = () => {
      let chunk: Buffer | null;
      while ((chunk = socket.read()) !== null) {
        data = Buffer.concat([data, chunk]);
        if (data.length > MAX_REPLY_BYTES) {
          cleanup(); reject(new Error('client.cliGui.remoteWorkspaceUnavailable')); return;
        }
        const end = data.indexOf(10);
        if (end < 0) continue;
        const result = data.subarray(0, end).toString('utf8');
        const remaining = data.subarray(end + 1);
        cleanup();
        if (remaining.length) socket.unshift(remaining);
        resolve(result);
        return;
      }
    };
    const failed = () => { cleanup(); reject(new Error('client.cliGui.remoteWorkspaceUnavailable')); };
    const closed = () => { cleanup(); reject(new Error('client.cliGui.remoteWorkspaceUnavailable')); };
    socket.on('readable', read);
    socket.once('error', failed);
    socket.once('close', closed);
    read();
  });
}

async function connect(context: RemoteWorkspaceContext, op: string,
  extra: Record<string, unknown> = {}) {
  if (!valid(context)) throw new Error('client.cliGui.remoteWorkspaceUnavailable');
  const socket = createConnection(address(context.address));
  await new Promise<void>((resolve, reject) => {
    socket.once('connect', resolve);
    socket.once('error', () => reject(new Error('client.cliGui.remoteWorkspaceUnavailable')));
  });
  socket.write(`${JSON.stringify({ bridgeToken: context.bridgeToken, workspaceToken: context.workspaceToken,
    op, ...extra })}\n`);
  let response: { ok?: boolean; error?: string; remotePort?: number };
  try { response = JSON.parse(await line(socket)) as typeof response; }
  catch { socket.destroy(); throw new Error('client.cliGui.remoteWorkspaceUnavailable'); }
  if (!response.ok) {
    socket.destroy();
    throw new Error(response.error ?? 'client.cliGui.remoteWorkspaceUnavailable');
  }
  return { socket, response };
}

export async function forwardRemoteWorkspace(context: RemoteWorkspaceContext, localPort: number) {
  const { socket, response } = await connect(context, 'forward', { localPort });
  socket.end();
  if (!Number.isInteger(response.remotePort) || Number(response.remotePort) < 1 || Number(response.remotePort) > 65535) {
    throw new Error('client.cliGui.remoteWorkspaceUnavailable');
  }
  return Number(response.remotePort);
}

export async function closeRemoteWorkspace(context: RemoteWorkspaceContext) {
  const { socket } = await connect(context, 'close');
  socket.end();
}

export async function configureRemoteWorkspace(context: RemoteWorkspaceContext, environment: Record<string, string>) {
  const { socket } = await connect(context, 'configure', { environment });
  socket.end();
}

export function remoteClaudeEnvironment(environment: Record<string, string>, context: RemoteWorkspaceContext,
  remotePort: number) {
  if (!valid(context) || !Number.isInteger(remotePort) || remotePort < 1 || remotePort > 65535) {
    throw new Error('client.cliGui.remoteWorkspaceUnavailable');
  }
  let endpoint: URL;
  try { endpoint = new URL(environment.ANTHROPIC_BASE_URL); }
  catch { throw new Error('client.cliGui.accountUnavailable'); }
  if (endpoint.protocol !== 'http:' || endpoint.hostname !== '127.0.0.1'
    || !Number.isInteger(Number(endpoint.port)) || Number(endpoint.port) < 1
    || endpoint.username || endpoint.password) {
    throw new Error('client.cliGui.accountUnavailable');
  }
  endpoint.port = String(remotePort);
  return { ...environment, ANTHROPIC_BASE_URL: endpoint.toString(), CLAUDE_CONFIG_DIR: context.remoteConfigDir };
}

export async function runRemoteClaudeProxy(args = process.argv.slice(4)) {
  const encoded = process.env.REMOTEAI_REMOTE_WORKSPACE_CONTEXT;
  if (!encoded) {
    let command: unknown;
    try { command = JSON.parse(process.env.REMOTEAI_LOCAL_CLAUDE_COMMAND ?? 'null'); } catch { command = null; }
    if (!Array.isArray(command) || !command.length || command.some(value => typeof value !== 'string')) {
      throw new Error('client.cliGui.remoteClaudeUnavailable');
    }
    const [file, ...prefix] = command as string[];
    const child = spawn(file, [...prefix, ...args], { stdio: 'inherit', windowsHide: true });
    const code = await new Promise<number>((resolve, reject) => {
      child.once('error', reject);
      child.once('exit', (exitCode, signal) => resolve(exitCode ?? (signal ? 1 : 0)));
    });
    process.exitCode = code;
    return;
  }

  let context: RemoteWorkspaceContext;
  try { context = JSON.parse(encoded) as RemoteWorkspaceContext; }
  catch { throw new Error('client.cliGui.remoteWorkspaceUnavailable'); }
  const { socket } = await connect(context, 'run', { args });
  process.stdin.pipe(socket);
  socket.pipe(process.stdout);
  await new Promise<void>((resolve, reject) => {
    socket.once('close', resolve);
    socket.once('error', () => reject(new Error('client.cliGui.remoteClaudeUnavailable')));
    process.stdin.once('error', reject);
  });
}
