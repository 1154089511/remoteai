import { isAbsolute } from 'node:path';
import { MAX_ATTACHMENTS } from '../../../shared/conversation/attachmentTypes';
import { externalPrompt } from '../../../shared/cli-gui/filePrompt';
import type { PaseoAgentHandle } from '@getpaseo/client';
import type { CliRequest } from '../../../shared/cli-gui/types';
import { cliImages } from './images';

// Only the host resolves a conversation mention. The public request has no snapshot field.
export type PreparedSend = Extract<CliRequest, { action: 'send' }> & { referenceContext?: string; phoneContext?: string };

// Claude's native replay omits image-only entries. This protocol marker retains the row;
// our saved original text is restored before presentation, including the empty string.
const IMAGE_ONLY_PROMPT = '[image]';

export function prepareMessage(agent: PaseoAgentHandle, request: PreparedSend) {
  if (agent.current()?.labels.remoteaiPhoneId !== request.phone?.deviceId
    || (request.phone ? !request.phoneContext : request.phoneContext !== undefined)) {
    throw new Error('client.cliGui.invalidRequest');
  }
  const images = cliImages(request.images);
  if (request.context && (typeof request.context !== 'string' || request.context.length > 128_000)) {
    throw new Error('client.cliGui.invalidRequest');
  }
  const attachments = request.attachments ?? [];
  if (!Array.isArray(attachments) || attachments.length > MAX_ATTACHMENTS || attachments.some(item =>
    !item || typeof item.name !== 'string' || !item.name.trim() || typeof item.path !== 'string'
    || /[\x00-\x1f\x7f]/u.test(item.path) || (item.kind === 'conversation'
      ? !/^codex-thread:\/\/[^/\\]{1,200}$/u.test(item.path) || item.data !== undefined
      : !isAbsolute(item.path)))) throw new Error('client.cliGui.invalidRequest');
  const files = attachments.filter(item => item.kind !== 'conversation');
  if (files.length !== attachments.length) {
    if (typeof request.referenceContext !== 'string' || !request.referenceContext.trim()
      || request.referenceContext.length > 400_000) throw new Error('client.cliGui.historyFailed');
  } else if (request.referenceContext !== undefined) throw new Error('client.cliGui.invalidRequest');
  if (typeof request.text !== 'string' || (!request.text.trim() && !images.length && !attachments.length)
    || request.text.length > 1_000_000 || typeof request.messageId !== 'string'
    || !request.messageId.trim() || request.messageId.length > 200) throw new Error('client.cliGui.invalidRequest');
  if (agent.archivedAt || agent.pendingPermissions?.length) throw new Error('client.cliGui.busy');
  const message = externalPrompt(request.text, files);
  const text = request.engine === 'claude' && !message.trim() && images.length ? IMAGE_ONLY_PROMPT : message;
  const prompt = [text, request.referenceContext, request.context, request.phoneContext].filter(Boolean).join('\n');
  return { prompt, images, attachments };
}
