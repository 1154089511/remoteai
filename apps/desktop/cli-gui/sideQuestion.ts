import { execFile } from 'node:child_process';
import { access } from 'node:fs/promises';
import { delimiter, isAbsolute, join } from 'node:path';
import type { PaseoAgent, PaseoAgentHandle } from '@getpaseo/client';
import { visibleUserContent } from '../../../shared/chat/conversationContext';
import { claudeAccount, claudeAccountEnvironment } from './claudeAccounts';
import type { CliRuntime } from './runtime';
import { managedCommand, packageCommand } from './version';

const SESSION_ID = /^[a-f\d]{8}-(?:[a-f\d]{4}-){3}[a-f\d]{12}$/i;
const CONTEXT_LIMIT = 32_000;
const MAX_ANSWER = 128_000;
const TIMEOUT_MS = 45_000;
type Runtime = Pick<CliRuntime, 'root' | 'accountBridge'>;

async function command(root: string) {
  const managed = await managedCommand(root, 'claude');
  if (managed) return managed;
  // Never resolve an executable relative to the conversation's working directory on Windows.
  for (const dir of (process.env.PATH ?? '').split(delimiter)) {
    if (!isAbsolute(dir)) continue;
    const file = join(dir, process.platform === 'win32' ? 'claude.exe' : 'claude');
    if (await access(file).then(() => true, () => false)) return [file];
    // Global npm installs expose claude.cmd on Windows. Resolve its package without a command shell.
    if (process.platform === 'win32' && await access(join(dir, 'claude.cmd')).then(() => true, () => false)) {
      const npm = await packageCommand(dir, 'claude');
      if (npm) return npm;
    }
  }
  throw new Error('client.cliGui.setupNeeded');
}

async function recentMessages(agent: PaseoAgentHandle) {
  const page = await agent.timeline.refetch({ limit: 50, projection: 'projected' });
  if (page.error || !page.agent) throw new Error('client.cliGui.historyFailed');
  const messages = [];
  let remaining = CONTEXT_LIMIT;
  for (const { item } of [...page.entries].reverse()) {
    if (item.type !== 'user_message' && item.type !== 'assistant_message') continue;
    const user = item.type === 'user_message';
    const text = user ? visibleUserContent([item.text]).map(part => part.text).join('') : item.text;
    if (!text.trim()) continue;
    messages.unshift({ role: user ? 'user' : 'assistant', text: text.slice(-remaining) });
    remaining -= text.length;
    if (remaining <= 0) break;
  }
  return messages;
}

async function prepare(agent: PaseoAgentHandle, snapshot: PaseoAgent, text: string, allowResume = true) {
  const args = ['-p', '--output-format', 'json', '--no-session-persistence', '--safe-mode',
    '--tools', '', '--strict-mcp-config', '--disable-slash-commands', '--max-turns', '1'];
  if (snapshot.model) args.push('--model', snapshot.model);
  const session = allowResume
    ? [snapshot.persistence?.sessionId, snapshot.runtimeInfo?.sessionId].find(id => id && SESSION_ID.test(id))
    : undefined;
  if (session) {
    args.push('--resume', session, '--fork-session');
    return { args, input: text };
  }
  // The first live turn may not have published its native session ID yet.
  const referenceMessages = await recentMessages(agent);
  return { args, input: JSON.stringify({ referenceMessages, question: text }) };
}

interface Question {
  file: string;
  args: string[];
  cwd: string;
  env: Record<string, string>;
  input: string;
  signal: AbortSignal;
}

function run(question: Question): Promise<string> {
  const { file, args, cwd, input, signal } = question;
  const env: NodeJS.ProcessEnv = { ...process.env, ...question.env, CLAUDE_CODE_SKIP_PROMPT_HISTORY: '1' };
  delete env.REMOTEAI_GUI_PROXY_TOKEN;
  delete env.REMOTEAI_GUI_PROXY_URL;
  return new Promise((resolve, reject) => {
    const failed = () => reject(new Error('client.cliGui.requestFailed'));
    const child = execFile(file, args, { cwd, env, signal, timeout: TIMEOUT_MS, killSignal: 'SIGKILL',
      windowsHide: true, encoding: 'utf8', maxBuffer: 1024 * 1024 }, (error, stdout) => {
      if (error) return failed();
      try {
        const reply = JSON.parse(stdout);
        if (reply.is_error || typeof reply.result !== 'string' || !reply.result.trim()
          || reply.result.length > MAX_ANSWER) return failed();
        resolve(reply.result);
      } catch { failed(); }
    });
    // Avoid exposing question text in command lines or echoing CLI diagnostics into worker logs.
    child.stdin?.on('error', failed);
    child.stdin?.end(input);
  });
}

/** Run a read-only, non-persistent Claude query without creating or sending to a Paseo agent. */
export async function sideQuestion(runtime: Runtime, agent: PaseoAgentHandle, text: string, signal: AbortSignal) {
  const snapshot = agent.current();
  if (!snapshot || snapshot.provider !== 'claude' || snapshot.archivedAt) throw new Error('client.cliGui.busy');
  const [file, ...prefix] = await command(runtime.root);
  // Remote Claude sessions use a VM-only mount and config directory. A side question is
  // deliberately read-only and local, so seed it from the projected conversation instead
  // of trying to resume a VM transcript from this computer.
  const localCwd = snapshot.labels.remoteaiLocalCwd;
  const remoteWorkspace = typeof localCwd === 'string';
  const cwd = remoteWorkspace ? localCwd : snapshot.cwd;
  if (remoteWorkspace && (!isAbsolute(cwd) || !await access(cwd).then(() => true, () => false))) {
    throw new Error('client.cliGui.invalidRequest');
  }
  const { args, input } = await prepare(agent, snapshot, text, !remoteWorkspace);
  const ask = (env: Record<string, string>) =>
    run({ file, args: [...prefix, ...args], env, cwd, input, signal });
  const { remoteaiClaudeAccount: account, remoteaiRoute: route } = snapshot.labels;
  if (account) return ask(claudeAccountEnvironment(await claudeAccount(runtime.root, account)));
  if (!route) throw new Error('client.cliGui.accountUnavailable');
  return (await runtime.accountBridge()).withSideRoute(route, ask);
}
