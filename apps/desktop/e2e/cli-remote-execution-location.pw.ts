import { expect, test } from '@playwright/test';
import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { localBackend, nativeShell } from './cli-gui-support';

const screenshots = resolve('../../.codex-tmp/remote-claude-location');
const profiles = [{ id: 'ubuntu-vm', name: 'Ubuntu VM', host: '192.0.2.10', port: 22,
  username: 'ubuntu', auth: 'key', fingerprint: 'SHA256:fixture', revision: 3 }];

test('desktop Claude new conversation can select a saved SSH execution host', async ({ page }) => {
  await mkdir(screenshots, { recursive: true });
  await page.setViewportSize({ width: 1440, height: 920 });
  await nativeShell(page);
  const fixture = await localBackend(page);
  await page.route('**/__codex_switch__/api/invoke', async route => {
    const { command } = route.request().postDataJSON();
    if (command === 'get_cloud_auth_state') {
      await route.fulfill({ json: { ok: true, result: { authenticated: true,
        baseUrl: 'https://account.example.test', userId: 'fixture-user' } } });
    } else if (command === 'cloud_ssh_profiles') {
      await route.fulfill({ json: { ok: true, result: profiles } });
    } else await route.fallback();
  });

  await page.goto('/e2e/cli-gui-harness.html?mode=local&native', { waitUntil: 'domcontentloaded' });
  const engine = page.locator('.cli-gui-engine:visible').first();
  await engine.click();
  await page.getByRole('menuitem', { name: 'Claude GUI', exact: true }).click();
  const location = page.getByRole('button', { name: /执行位置/ });
  await expect(location).toContainText('本机');
  await page.screenshot({ path: resolve(screenshots, 'desktop-local-this-computer.png'), animations: 'disabled' });

  await location.click();
  const profile = page.getByRole('menuitem', { name: 'Ubuntu VM · ubuntu@192.0.2.10:22', exact: true });
  await expect(profile).toBeVisible();
  await page.screenshot({ path: resolve(screenshots, 'desktop-local-host-menu.png'), animations: 'disabled' });
  await profile.click();
  await expect(location).toContainText('Ubuntu VM');
  await page.screenshot({ path: resolve(screenshots, 'desktop-local-ubuntu-vm-selected.png'), animations: 'disabled' });

  const input = page.locator('.cli-gui-codex-content [contenteditable=true]:visible, .cli-gui-codex-content textarea:visible').first();
  await input.fill('Check the local project through the Ubuntu VM.');
  await page.getByRole('button', { name: '发送消息', exact: true }).click();
  await expect.poll(() => fixture.calls.some(call => call.action === 'create'
    && call.remoteTarget?.profileId === 'ubuntu-vm' && call.remoteTarget.profileRevision === 3)).toBe(true);
});
