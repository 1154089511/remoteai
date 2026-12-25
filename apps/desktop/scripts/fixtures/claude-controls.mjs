import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';

async function until(read) {
  for (let attempt = 0; attempt < 200; attempt++) {
    const result = await read();
    if (result) return result;
    await delay(200);
  }
  throw new Error('Timed out waiting for the Claude turn');
}

export function claudeControls() {
  const marker = crypto.randomUUID();
  const question = crypto.randomUUID();
  const steering = crypto.randomUUID();
  const answer = crypto.randomUUID();
  const calls = [];
  let release;
  const hold = new Promise(resolve => { release = resolve; });

  async function respond(body, route) {
    const text = JSON.stringify(body.messages);
    if (!text.includes(marker) && !text.includes(question)) return;
    calls.push({ text, route, tools: body.tools?.length ?? 0 });
    if (text.includes(question)) return answer;
    if (calls.length === 1) await hold;
    return 'Main task completed.';
  }

  async function verify(request, root) {
    const engine = 'claude';
    const { id } = await request({ engine, action: 'create', cwd: root, model: 'remoteai-test-model', effort: 'high' });
    const send = (action, params = {}) => request({ id, engine, action, ...params });
    try {
      await send('send', { text: marker, messageId: crypto.randomUUID() });
      await until(() => calls.length);
      const start = await send('read');
      assert.equal(start.session.status, 'running');
      const steerTurnId = start.session.activeTurnId;
      assert.ok(steerTurnId);
      const messageId = crypto.randomUUID();
      await send('send', { text: steering, messageId, enqueue: true });
      const reply = await send('sideQuestion', { text: question });
      assert.equal(reply.answer, answer);
      const side = calls.find(call => call.text.includes(question));
      assert.ok(side.text.includes(marker), 'the side question needs the original context');
      assert.equal(side.tools, 0);
      assert.notEqual(side.route, calls[0].route);
      const during = await send('read');
      assert.equal(during.session.activeTurnId, steerTurnId);
      assert.equal(during.queue[0].id, messageId);
      assert.deepEqual(during.entries, start.entries);
      await send('queue', { command: 'queueSendNow', messageId, steerTurnId });
      const steered = await send('read');
      assert.equal(steered.session.activeTurnId, steerTurnId);
      assert.equal(steered.queue?.length ?? 0, 0);
      assert.ok(steered.entries.some(row => row.text === steering));
    } finally { release(); }
    const completed = await until(async () => {
      const page = await send('read');
      return calls.some(call => call.text.includes(steering)) && page.session.status === 'idle' && page;
    });
    const main = calls.filter(call => call.route === calls[0].route);
    assert.ok(main.some(call => call.text.includes(steering)));
    for (const value of [question, answer]) {
      assert.ok(main.every(call => !call.text.includes(value)));
      assert.ok(!JSON.stringify(completed.entries).includes(value));
    }
    await send('archive');
    console.log('Claude isolated side question and same-turn steering passed.');
  }
  return { respond, verify };
}
