import { afterEach, expect, it, vi } from 'vitest';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, relative } from 'node:path';
import type { PaseoClient } from '@getpaseo/client';
import { CliRuntime } from './runtime';
import { CliService } from './service';
import { sideQuestion } from './sideQuestion';
import { CliQueues } from './queue';
import { CliImages } from './images';

vi.mock('./sideQuestion', () => ({ sideQuestion: vi.fn() }));

const target = { id: 'owned', engine: 'claude' } as const;
const send = { ...target, action: 'send', text: 'Adjust', messageId: 'message', steerTurnId: 'A' } as const;
const ask = { ...target, action: 'sideQuestion', text: 'Explain?' } as const;
const sessions: CliService[] = [];

async function fixture() {
  const root = await mkdtemp(join(tmpdir(), 'remoteai-claude-controls-'));
  const current = { id: target.id, provider: 'claude', status: 'running', model: 'sonnet', cwd: root,
    labels: { remoteai: 'cli-gui', remoteaiClaudeAccount: 'original' }, updatedAt: new Date().toISOString(),
    activeTurn: { turnId: 'A' }, pendingPermissions: [] };
  const subscribe = () => Object.assign(vi.fn(), { ready: Promise.resolve() });
  const agent = { ...current, current: () => current, refresh: async () => ({ agent: current }),
    send: vi.fn(), reload: vi.fn(), timeline: { subscribe, refetch: async () => ({ agent: current, entries: [] }) } };
  const client = { agents: { ref: () => agent } } as unknown as PaseoClient;
  const steer = vi.fn(async () => {});
  const service = new CliService({ root, steer, connect: async () => client,
    status: async () => ({ status: 'ready', version: '0.15.4' }), install() {}, close: async () => {},
    accountBridge: async () => { throw new Error('Must not reconfigure a running session'); } }, vi.fn());
  sessions.push(service);
  return { service, agent, steer, root };
}

afterEach(async () => {
  vi.unstubAllEnvs();
  vi.clearAllMocks();
  for (const service of sessions.splice(0)) {
    await service.close();
    const path = service.runtime.root;
    expect(relative(tmpdir(), path)).toMatch(/^remoteai-claude-controls-[^\\/]+$/);
    await rm(path, { recursive: true, force: true });
  }
});

it('uses strict provider admission and never replaces a turn when it changes or refuses input', async () => {
  vi.stubEnv('PATH', process.env.PATH);
  const runtime = new CliRuntime('/unused', vi.fn());
  const steerAgentRun = vi.fn().mockResolvedValue({ status: 'unavailable' });
  const manager = { getAgent: () => ({ activeTurnId: 'A' }), steerAgentRun, steerOrReplaceActiveTurn: vi.fn() };
  Reflect.set(runtime, 'daemon', { agentManager: manager });
  await expect(runtime.steer('owned', 'B', 'message', 'one')).rejects.toThrow('steerUnavailable');
  expect(steerAgentRun).not.toHaveBeenCalled();
  await expect(runtime.steer('owned', 'A', 'message', 'two')).rejects.toThrow('steerUnavailable');
  expect(steerAgentRun).toHaveBeenCalledExactlyOnceWith('owned', 'message', { clientMessageId: 'two' });
  expect(manager.steerOrReplaceActiveTurn).not.toHaveBeenCalled();
});

it('routes an explicit steer with image data and leaves the interrupted and ordinary send paths untouched', async () => {
  const { service, agent, steer } = await fixture();
  const images = ['data:image/png;base64,aGVsbG8='];
  await service.request({ ...send, images });
  expect(steer).toHaveBeenCalledExactlyOnceWith('owned', 'A', [
    { type: 'text', text: 'Adjust' }, { type: 'image', mimeType: 'image/png', data: 'aGVsbG8=' },
  ], 'message');
  await expect(service.request({ ...send, steerTurnId: 'B' })).rejects.toThrow('steerUnavailable');
  await expect(service.request({ ...send, enqueue: true })).rejects.toThrow('invalidRequest');
  await expect(service.request({ ...send, context: 'handoff' })).rejects.toThrow('invalidRequest');
  await expect(service.request({ ...send, steerTurnId: undefined })).rejects.toThrow('busy');
  Object.assign(agent, { pendingPermissions: [{ id: 'approval' }] });
  await expect(service.request(send)).rejects.toThrow('busy');
  Object.assign(agent, { pendingPermissions: [] });
  agent.status = 'idle';
  await expect(service.request(send)).rejects.toThrow('steerUnavailable');
  expect(agent.send).not.toHaveBeenCalled();
  expect(agent.reload).not.toHaveBeenCalled();
  expect(steer).toHaveBeenCalledTimes(1);
});

it('retains rejected queue drafts without creating ghost images or delivering them on a later turn', async () => {
  const { service, agent, steer, root } = await fixture();
  await service.request({ ...send, steerTurnId: undefined, enqueue: true, images: ['data:image/png;base64,QQ=='] });
  const action = { ...target, action: 'queue', messageId: 'message', command: 'queueSendNow' } as const;
  await expect(service.request(action)).rejects.toThrow('busy');
  steer.mockRejectedValueOnce(new Error('client.cliGui.steerUnavailable'));
  await expect(service.request({ ...action, steerTurnId: 'A' })).rejects.toThrow('steerUnavailable');
  expect(await new CliImages(root).message('owned', 1)).toBeUndefined();
  const queue = new CliQueues(root);
  expect(await queue.items(target)).toMatchObject([{ id: 'message', busy: false, text: 'Adjust' }]);
  expect(await queue.pending(target)).toBe(false);
  await service.request({ ...action, steerTurnId: 'A' });
  expect(await new CliQueues(root).items(target)).toEqual([]);
  expect(agent.reload).not.toHaveBeenCalled();
  expect(agent.send).not.toHaveBeenCalled();
});

it('allows live steering while one independent question runs and rejects duplicates or mismatched targets', async () => {
  const { service, steer, agent } = await fixture();
  let finish!: (text: string) => void;
  vi.mocked(sideQuestion).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  const question = service.request(ask);
  await vi.waitFor(() => expect(sideQuestion).toHaveBeenCalledOnce());
  await expect(service.request(ask)).rejects.toThrow('busy');
  await expect(service.request({ ...ask, engine: 'gemini' })).rejects.toThrow('invalidRequest');
  await expect(service.request({ ...ask, text: ' ' })).rejects.toThrow('invalidRequest');
  await expect(service.request({ ...ask, revision: 3 })).rejects.toThrow('busy');
  await expect(service.request({ ...ask, phone: { deviceId: 'wrong', name: 'Phone' } })).rejects.toThrow('invalidRequest');
  await service.request(send);
  expect(steer).toHaveBeenCalledOnce();
  finish('Answer');
  await expect(question).resolves.toEqual({ answer: 'Answer' });
  expect(agent.send).not.toHaveBeenCalled();
  expect(agent.reload).not.toHaveBeenCalled();
  expect(await service.request({ engine: 'claude', action: 'status' })).toMatchObject({
    sideQuestionV1: true, steerV1: true,
  });
  expect(await service.request({ engine: 'gemini', action: 'status' })).not.toHaveProperty('steerV1');
});
