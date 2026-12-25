import { expect, test, type Page } from '@playwright/test';
import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { draftText, localBackend, nativeShell } from './cli-gui-support';
import type { createCliGuiFixture } from './cli-gui-fixture';

type Fixture = ReturnType<typeof createCliGuiFixture>;
const modes = ['local', 'hosted', 'remote', 'web', 'mobile'] as const;
type Mode = typeof modes[number];
const queries: Record<Mode, string> = {
  local: 'mode=local&native', hosted: 'mode=local', remote: 'mode=remote&native',
  web: 'mode=web&native', mobile: 'mode=web&swipe',
};
const screens = resolve('../../.codex-tmp/claude-work/screens');
const messages = [
  { id: '1', first: 1, last: 1, role: 'user' as const, text: '请检查项目结构。' },
  { id: '2', first: 2, last: 2, role: 'assistant' as const, text: '正在检查共享组件和现有测试。' },
];

async function open(page: Page, mode: Mode, dark: boolean, direct = false) {
  await mkdir(screens, { recursive: true });
  const mobile = mode === 'mobile';
  const hosted = mode === 'hosted';
  const local = mode === 'local' || hosted;
  await page.setViewportSize(mobile ? { width: 390, height: 844 } : { width: dark ? 960 : 1360, height: 900 });
  if (direct) await page.addInitScript(() => localStorage.setItem('codex-switch:message-queue-enabled', 'false'));
  if (mode === 'local') await nativeShell(page);
  // A headless server serves the desktop UI over HTTP without a native shell or a Codex installation.
  const fixture = await localBackend(page, true, { codexReady: !hosted });
  const query = queries[mode];
  await page.goto('/e2e/cli-gui-harness.html?' + query + (dark ? '&dark&large' : ''), { waitUntil: 'domcontentloaded' });
  const panel = page.locator('.cli-gui-codex-content:visible');
  await expect(panel).toBeVisible({ timeout: 60_000 });
  if (local) fixture.setHistory('claude', [...messages], 'running');
  else await page.evaluate(items => (Reflect.get(window, 'cliFixture') as Fixture)
    .setHistory('claude', items, 'running'), messages);
  const expand = page.getByRole('button', { name: /^(展开对话列表|打开聊天列表)$/ });
  if (await expand.isVisible()) await expand.click();
  await page.locator('[data-cli-thread="claude-history"] button:visible').first().click({ timeout: 15_000 });
  await expect(panel).toContainText(messages[1].text);
  const input = panel.locator('[contenteditable=true]:visible, textarea:visible').first();
  const calls = () => local ? Promise.resolve(fixture.calls) : page.evaluate(() =>
    (Reflect.get(window, 'cliFixture') as Fixture).calls);
  const capture = (state: string) => page.screenshot({ animations: 'disabled',
    path: resolve(screens, [mode, dark ? 'dark-large' : 'light', state].join('-') + '.png') });
  const setAnswer = async (value: string) => {
    if (local) fixture.setSideAnswer(value);
    else await page.evaluate(text => (Reflect.get(window, 'cliFixture') as Fixture).setSideAnswer(text), value);
  };
  return { input, panel, capture, calls, setAnswer };
}

const longAnswer = Array.from({ length: 36 }, (_, index) =>
  `${index + 1}. 检查项目结构，确认现有测试覆盖共享组件。`).join('\n');

async function scrollAnswer(page: Page, mobile: boolean) {
  const answer = page.getByRole('status').filter({ hasText: '36. 检查项目结构' });
  await expect(answer).toBeVisible();
  await expect.poll(() => answer.evaluate(node => node.scrollHeight > node.clientHeight)).toBe(true);
  if (mobile) {
    const box = (await answer.boundingBox())!;
    const session = await page.context().newCDPSession(page);
    const x = box.x + box.width / 2;
    for (let swipe = 0; swipe < 14; swipe++) {
      if (await answer.evaluate(node => node.scrollHeight <= node.clientHeight + node.scrollTop + 2)) break;
      for (let step = 0; step <= 5; step++) {
        const y = box.y + box.height * (0.9 - step * 0.16);
        await session.send('Input.dispatchTouchEvent', {
          type: step === 0 ? 'touchStart' : 'touchMove', touchPoints: [{ x, y }],
        });
      }
      await session.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    }
    await session.detach();
  } else {
    await answer.hover();
    await page.mouse.wheel(0, 6000);
  }
  await expect.poll(() => answer.evaluate(node => node.scrollHeight - node.clientHeight - node.scrollTop))
    .toBeLessThanOrEqual(2);
}

for (const mode of modes) {
  for (const dark of [false, true]) {
    test(`${mode} Claude side question and steer ${dark ? 'dark large' : 'light'}`, async ({ page }) => {
      const { input, panel, calls, capture, setAnswer } = await open(page, mode, dark);
      const followUp = '请优先检查会话切换。';
      await input.fill(followUp);
      if (mode === 'mobile') await page.getByRole('button', { name: '添加内容', exact: true }).click();
      await page.getByRole(mode === 'mobile' ? 'menuitem' : 'button', { name: '独立旁问', exact: true }).click();
      const question = page.getByRole('textbox', { name: '想顺便问什么？', exact: true });
      await question.fill('这次检查包括哪些内容？');
      await page.getByRole('button', { name: '发送', exact: true }).click();
      const answer = page.getByText('这次检查包括共享组件和现有测试。', { exact: true });
      await expect(answer).toBeVisible();
      expect(await answer.evaluate(node => node.scrollHeight <= node.clientHeight)).toBe(true);
      await expect.poll(() => draftText(input)).toBe(followUp);
      await capture('question');
      const sent = (await calls()).filter(call => ['sideQuestion', 'send', 'stop'].includes(call.action));
      expect(sent).toEqual([expect.objectContaining({ action: 'sideQuestion', id: 'claude-history' })]);
      await setAnswer(longAnswer);
      await question.fill('列出检查项。');
      await page.getByRole('button', { name: '发送', exact: true }).click();
      await scrollAnswer(page, mode === 'mobile');
      await capture('overflow');
      await page.getByRole('button', { name: '关闭', exact: true }).last().click();
      await expect(answer).toBeHidden();
      const sendLabel = mode === 'local' || mode === 'hosted' ? '加入待发送' : '发送消息';
      await panel.getByRole('button', { name: sendLabel, exact: true }).click();
      const steer = panel.getByRole('button', { name: '调整方向', exact: true });
      await expect(steer).toBeEnabled();
      await capture('queue');
      await steer.click();
      await expect(steer).toBeHidden();
      await expect(panel).toContainText(followUp);
      expect((await calls()).filter(call => call.action === 'queue')).toEqual([
        expect.objectContaining({ command: 'queueSendNow', steerTurnId: 'live-turn', id: 'claude-history' }),
      ]);
      await capture('steered');
    });
  }
  test(`${mode} Claude /btw and direct steering with queue off`, async ({ page }) => {
    const { input, panel, calls } = await open(page, mode, false, true);
    await input.fill('/btw 这次检查包括哪些内容？');
    const send = panel.getByRole('button', { name: '发送消息', exact: true });
    await send.click();
    await expect(page.getByText('这次检查包括共享组件和现有测试。', { exact: true })).toBeVisible();
    if (mode === 'mobile') await page.getByRole('button', { name: '关闭', exact: true }).last().click();
    else await page.keyboard.press('Escape');
    await input.fill('请优先检查会话切换。');
    await send.click();
    await expect.poll(() => draftText(input)).toBe('');
    const delivery = (await calls()).filter(call => call.action === 'send' || call.action === 'stop');
    expect(delivery).toEqual([expect.objectContaining({ text: '请优先检查会话切换。', steerTurnId: 'live-turn' })]);
    expect(delivery[0]).not.toHaveProperty('enqueue');
  });
}
